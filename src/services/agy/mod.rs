//! Background `agy acp --stdio` process manager and async event bridge.

pub(crate) mod context;
pub(crate) mod protocol;
pub(crate) mod settings;

use std::collections::HashMap;
use std::env;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use serde_json::{Value, json};

use self::protocol::{
    AgentInfo, ConfigOption, IncomingMessage, PermissionOutcome, PermissionRequest, PromptBlock,
    SessionOpened, SessionSummary, SessionUpdate, UsageInfo,
};
use crate::services::elicitation::{self, ElicitationRequest, ElicitationResponse};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgyLaunchConfig {
    pub(crate) agent: Option<String>,
    pub(crate) workspace: PathBuf,
    pub(crate) sandbox: bool,
    pub(crate) skip_permissions: bool,
    pub(crate) additional_dirs: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) enum AgyEvent {
    Connected(AgentInfo),
    AuthRequired {
        message: String,
    },
    SessionsListed {
        project_only: bool,
        sessions: Vec<SessionSummary>,
    },
    SessionOpened {
        replayed: bool,
        opened: SessionOpened,
    },
    SessionUpdate {
        session_id: String,
        update: SessionUpdate,
    },
    ConfigUpdated {
        session_id: String,
        config_id: String,
        config_options: Vec<ConfigOption>,
    },
    PermissionRequested(PermissionRequest),
    ElicitationRequested(ElicitationRequest),
    ElicitationCompleted(String),
    PromptFinished {
        turn_id: u64,
        stop_reason: String,
        usage: Option<UsageInfo>,
    },
    RequestError {
        context: String,
        message: String,
    },
    Exited {
        message: String,
    },
}

enum WorkerCommand {
    SendRequest {
        method: &'static str,
        params: Value,
        pending: PendingRequest,
    },
    SendNotification {
        method: &'static str,
        params: Value,
    },
    SendRaw(Value),
    Shutdown,
}

enum PendingRequest {
    Initialize,
    Authenticate,
    ListSessions {
        project_only: bool,
    },
    NewSession,
    LoadSession {
        session_id: String,
    },
    SetConfigOption {
        session_id: String,
        config_id: String,
    },
    Prompt {
        turn_id: u64,
    },
    CloseSession,
}

pub(crate) struct AgyWorker {
    tx: mpsc::Sender<WorkerCommand>,
    rx: async_channel::Receiver<AgyEvent>,
    child: Arc<Mutex<Option<Child>>>,
}

impl AgyWorker {
    #[cfg(test)]
    pub(crate) fn capture_prompts() -> (Self, impl Fn() -> Option<Value>) {
        let (tx, commands) = mpsc::channel();
        let (_, rx) = async_channel::bounded(1);
        let worker = Self {
            tx,
            rx,
            child: Arc::new(Mutex::new(None)),
        };
        (worker, move || {
            commands.try_iter().find_map(|command| match command {
                WorkerCommand::SendRequest {
                    method: "session/prompt",
                    params,
                    ..
                } => Some(params),
                _ => None,
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn capture_raw() -> (Self, impl Fn() -> Option<Value>) {
        let (tx, commands) = mpsc::channel();
        let (_, rx) = async_channel::bounded(1);
        let worker = Self {
            tx,
            rx,
            child: Arc::new(Mutex::new(None)),
        };
        (worker, move || {
            commands.try_iter().find_map(|command| match command {
                WorkerCommand::SendRaw(frame) => Some(frame),
                _ => None,
            })
        })
    }

    pub(crate) fn spawn(config: AgyLaunchConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (ev_tx, ev_rx) = async_channel::bounded::<AgyEvent>(512);
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let child_for_thread = Arc::clone(&child_slot);

        thread::Builder::new()
            .name("zeod-agy-acp".into())
            .spawn(move || run_worker(config, cmd_rx, ev_tx, child_for_thread))
            .expect("spawn agy acp thread");

        Self {
            tx: cmd_tx,
            rx: ev_rx,
            child: child_slot,
        }
    }

    pub(crate) fn events(&self) -> async_channel::Receiver<AgyEvent> {
        self.rx.clone()
    }

    pub(crate) fn list_sessions(&self, cwd: Option<&Path>) {
        let params = match cwd {
            Some(dir) => json!({ "cwd": dir.to_string_lossy() }),
            None => json!({}),
        };
        let _ = self.tx.send(WorkerCommand::SendRequest {
            method: "session/list",
            params,
            pending: PendingRequest::ListSessions {
                project_only: cwd.is_some(),
            },
        });
    }

    pub(crate) fn new_session(&self, cwd: &Path, servers: &[super::capabilities::Server]) {
        let _ = self.tx.send(WorkerCommand::SendRequest {
            method: "session/new",
            params: json!({
                "cwd": cwd.to_string_lossy(),
                "mcpServers": servers.iter().map(|s|s.acp()).collect::<Vec<_>>(),
            }),
            pending: PendingRequest::NewSession,
        });
    }

    pub(crate) fn load_session(
        &self,
        session_id: String,
        cwd: &Path,
        servers: &[super::capabilities::Server],
    ) {
        let _ = self.tx.send(WorkerCommand::SendRequest {
            method: "session/load",
            params: json!({
                "sessionId": session_id,
                "cwd": cwd.to_string_lossy(),
                "mcpServers": servers.iter().map(|s|s.acp()).collect::<Vec<_>>(),
            }),
            pending: PendingRequest::LoadSession { session_id },
        });
    }

    pub(crate) fn close_session(&self, session_id: &str) {
        let _ = self.tx.send(WorkerCommand::SendRequest {
            method: "session/close",
            params: json!({ "sessionId": session_id }),
            pending: PendingRequest::CloseSession,
        });
    }

    pub(crate) fn set_config_option(&self, session_id: &str, config_id: &str, value: &str) -> bool {
        self.tx
            .send(WorkerCommand::SendRequest {
                method: "session/set_config_option",
                params: json!({
                    "sessionId": session_id,
                    "configId": config_id,
                    "value": value,
                }),
                pending: PendingRequest::SetConfigOption {
                    session_id: session_id.into(),
                    config_id: config_id.into(),
                },
            })
            .is_ok()
    }

    pub(crate) fn send_prompt(
        &self,
        session_id: &str,
        turn_id: u64,
        blocks: Vec<PromptBlock>,
    ) -> bool {
        let prompt: Vec<Value> = blocks.into_iter().map(|b| b.to_json()).collect();
        self.tx
            .send(WorkerCommand::SendRequest {
                method: "session/prompt",
                params: json!({
                    "sessionId": session_id,
                    "prompt": prompt,
                }),
                pending: PendingRequest::Prompt { turn_id },
            })
            .is_ok()
    }

    pub(crate) fn cancel_session(&self, session_id: &str) {
        let _ = self.tx.send(WorkerCommand::SendNotification {
            method: "session/cancel",
            params: json!({ "sessionId": session_id }),
        });
    }

    pub(crate) fn authenticate(&self, method_id: &str) {
        let _ = self.tx.send(WorkerCommand::SendRequest {
            method: "authenticate",
            params: json!({ "methodId": method_id }),
            pending: PendingRequest::Authenticate,
        });
    }

    pub(crate) fn respond_permission(&self, request_id: &Value, outcome: &PermissionOutcome) {
        let _ = self
            .tx
            .send(WorkerCommand::SendRaw(protocol::permission_response_json(
                request_id, outcome,
            )));
    }

    pub(crate) fn respond_elicitation(&self, request_id: &Value, response: &ElicitationResponse) {
        let _ = self
            .tx
            .send(WorkerCommand::SendRaw(response.to_acp_json(request_id)));
    }
}

impl Drop for AgyWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerCommand::Shutdown);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(crate) fn discover_agy_binary() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "agy.exe" } else { "agy" };
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            let candidate = PathBuf::from(local)
                .join("Programs")
                .join("agy")
                .join("bin")
                .join("agy.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if let Some(home) = env::var_os("USERPROFILE") {
            let home = PathBuf::from(home);
            for rel in [
                r".local\bin\agy.exe",
                r".antigravity\bin\agy.exe",
                r"AppData\Local\Programs\agy\bin\agy.exe",
            ] {
                let candidate = home.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = env::var_os("HOME") {
            let candidate = PathBuf::from(home).join(".local/bin/agy");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Launch `agy acp --login` in the background to trigger browser OAuth login.
pub(crate) fn spawn_login() -> Result<(), String> {
    let bin = discover_agy_binary()
        .ok_or_else(|| "Antigravity CLI (`agy`) was not found on PATH.".to_owned())?;
    let mut cmd = Command::new(bin);
    cmd.args(["acp", "--login"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_hidden_window(&mut cmd);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start Antigravity sign-in: {e}"))
}

fn configure_hidden_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn run_worker(
    config: AgyLaunchConfig,
    cmd_rx: mpsc::Receiver<WorkerCommand>,
    ev_tx: async_channel::Sender<AgyEvent>,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
    let Some(binary) = discover_agy_binary() else {
        let _ = ev_tx.send_blocking(AgyEvent::Exited {
            message:
                "Antigravity CLI (`agy`) was not found. Install `agy` and ensure it is on PATH."
                    .into(),
        });
        return;
    };

    let mut cmd = Command::new(&binary);
    cmd.arg("acp").arg("--stdio");
    if let Some(agent) = &config.agent {
        cmd.arg("--agent").arg(agent);
    }
    if config.sandbox {
        cmd.arg("--sandbox");
    }
    if config.skip_permissions {
        cmd.arg("--dangerously-skip-permissions");
    }
    for dir in &config.additional_dirs {
        cmd.arg("--add-dir").arg(dir);
    }
    cmd.current_dir(&config.workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_hidden_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = ev_tx.send_blocking(AgyEvent::Exited {
                message: format!("Could not launch Antigravity CLI: {e}"),
            });
            return;
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = ev_tx.send_blocking(AgyEvent::Exited {
            message: "Antigravity CLI stdin could not be opened.".into(),
        });
        let _ = child.kill();
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = ev_tx.send_blocking(AgyEvent::Exited {
            message: "Antigravity CLI stdout could not be opened.".into(),
        });
        let _ = child.kill();
        return;
    };
    let stderr = child.stderr.take();

    if let Ok(mut guard) = child_slot.lock() {
        *guard = Some(child);
    }

    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(err_stream) = stderr {
        let tail = Arc::clone(&stderr_tail);
        let _ = thread::Builder::new()
            .name("zeod-agy-stderr".into())
            .spawn(move || {
                let reader = BufReader::new(err_stream);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(mut buf) = tail.lock() {
                        if buf.len() > 2048 {
                            buf.clear();
                        }
                        if !buf.is_empty() {
                            buf.push('\n');
                        }
                        buf.push_str(&line);
                    }
                }
            });
    }

    let pending_map: Arc<Mutex<HashMap<u64, PendingRequest>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (raw_reply_tx, raw_reply_rx) = mpsc::channel::<Value>();

    // Reader thread: decodes stdout JSON-RPC lines and emits normalized AgyEvents.
    let reader_pending = Arc::clone(&pending_map);
    let reader_ev = ev_tx.clone();
    let reader_ws = config.workspace.clone();
    let reader_tail = Arc::clone(&stderr_tail);
    let reader_handle = thread::Builder::new()
        .name("zeod-agy-stdout".into())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some(msg) = protocol::parse_incoming_line(trimmed) else {
                    continue;
                };
                match msg {
                    IncomingMessage::Response { id, result } => {
                        let req = reader_pending
                            .lock()
                            .ok()
                            .and_then(|mut map| map.remove(&id));
                        if let Some(pending) = req {
                            handle_response(pending, result, &reader_ev);
                        }
                    }
                    IncomingMessage::Notification { method, params } => {
                        if method == "session/update"
                            && let Some((session_id, update)) =
                                protocol::parse_session_update(&params, &reader_ws)
                        {
                            let _ = reader_ev
                                .send_blocking(AgyEvent::SessionUpdate { session_id, update });
                        } else if method == "elicitation/complete"
                            && let Some(elicitation_id) =
                                params.get("elicitationId").and_then(Value::as_str)
                        {
                            let _ = reader_ev.send_blocking(AgyEvent::ElicitationCompleted(
                                elicitation_id.to_owned(),
                            ));
                        }
                    }
                    IncomingMessage::ServerRequest { id, method, params } => {
                        if method == "session/request_permission" {
                            if let Some(req) =
                                protocol::parse_permission_request(id.clone(), &params)
                            {
                                let _ = reader_ev.send_blocking(AgyEvent::PermissionRequested(req));
                            } else {
                                let _ = raw_reply_tx.send(protocol::permission_response_json(
                                    &id,
                                    &PermissionOutcome::Cancelled,
                                ));
                            }
                        } else if method == "elicitation/create" {
                            if let Some(req) =
                                elicitation::parse_acp_elicitation(id.clone(), &params)
                            {
                                let _ =
                                    reader_ev.send_blocking(AgyEvent::ElicitationRequested(req));
                            } else {
                                let _ =
                                    raw_reply_tx.send(ElicitationResponse::Cancel.to_acp_json(&id));
                            }
                        } else {
                            let _ = raw_reply_tx
                                .send(protocol::unsupported_method_response(&id, &method));
                        }
                    }
                }
            }
            let tail = reader_tail
                .lock()
                .ok()
                .map(|s| s.clone())
                .unwrap_or_default();
            let detail = tail
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("Antigravity CLI session ended.");
            let _ = reader_ev.send_blocking(AgyEvent::Exited {
                message: detail.to_owned(),
            });
        });

    // Send ACP initialize immediately on startup.
    let mut next_id = 1u64;
    let init_params = json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": {
                "readTextFile": false,
                "writeTextFile": false,
            },
            "terminal": false,
            "elicitation": {
                "form": {},
                "url": {},
            },
        },
        "clientInfo": {
            "name": "zeod",
            "version": env!("CARGO_PKG_VERSION"),
        }
    });
    if let Ok(mut map) = pending_map.lock() {
        map.insert(next_id, PendingRequest::Initialize);
    }
    if write_json_line(
        &mut stdin,
        &protocol::request_json(next_id, "initialize", init_params),
    )
    .is_err()
    {
        return;
    }
    next_id += 1;

    // Writer loop: serializes outgoing requests, notifications, and permission replies.
    loop {
        while let Ok(reply) = raw_reply_rx.try_recv() {
            if write_json_line(&mut stdin, &reply).is_err() {
                break;
            }
        }
        match cmd_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(WorkerCommand::SendRequest {
                method,
                params,
                pending,
            }) => {
                let id = next_id;
                next_id += 1;
                if let Ok(mut map) = pending_map.lock() {
                    map.insert(id, pending);
                }
                let frame = protocol::request_json(id, method, params);
                if write_json_line(&mut stdin, &frame).is_err() {
                    break;
                }
            }
            Ok(WorkerCommand::SendNotification { method, params }) => {
                let frame = protocol::notification_json(method, params);
                if write_json_line(&mut stdin, &frame).is_err() {
                    break;
                }
            }
            Ok(WorkerCommand::SendRaw(frame)) => {
                if write_json_line(&mut stdin, &frame).is_err() {
                    break;
                }
            }
            Ok(WorkerCommand::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }

    drop(stdin);
    if let Ok(mut guard) = child_slot.lock()
        && let Some(mut child) = guard.take()
    {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Ok(handle) = reader_handle {
        let _ = handle.join();
    }
}

fn write_json_line(stdin: &mut impl Write, frame: &Value) -> std::io::Result<()> {
    serde_json::to_writer(&mut *stdin, frame)?;
    stdin.write_all(b"\n")?;
    stdin.flush()
}

fn handle_response(
    pending: PendingRequest,
    result: Result<Value, protocol::RpcError>,
    ev_tx: &async_channel::Sender<AgyEvent>,
) {
    match (pending, result) {
        (PendingRequest::Initialize, Ok(val)) => {
            let info = protocol::parse_initialize_result(&val);
            let _ = ev_tx.send_blocking(AgyEvent::Connected(info));
        }
        (PendingRequest::Authenticate, Ok(_)) => {}
        (PendingRequest::ListSessions { project_only }, Ok(val)) => {
            let sessions = protocol::parse_session_list(&val);
            let _ = ev_tx.send_blocking(AgyEvent::SessionsListed {
                project_only,
                sessions,
            });
        }
        (PendingRequest::NewSession, Ok(val)) => {
            if let Some(opened) = protocol::parse_session_opened(&val, None) {
                let _ = ev_tx.send_blocking(AgyEvent::SessionOpened {
                    replayed: false,
                    opened,
                });
            }
        }
        (PendingRequest::LoadSession { session_id }, Ok(val)) => {
            if let Some(opened) = protocol::parse_session_opened(&val, Some(&session_id)) {
                let _ = ev_tx.send_blocking(AgyEvent::SessionOpened {
                    replayed: true,
                    opened,
                });
            }
        }
        (
            PendingRequest::SetConfigOption {
                session_id,
                config_id,
            },
            Ok(val),
        ) => {
            let _ = ev_tx.send_blocking(AgyEvent::ConfigUpdated {
                session_id,
                config_id,
                config_options: protocol::parse_config_options(&val["configOptions"]),
            });
        }
        (PendingRequest::Prompt { turn_id }, Ok(val)) => {
            let stop_reason = val
                .get("stopReason")
                .and_then(Value::as_str)
                .unwrap_or("end_turn")
                .to_owned();
            let usage = val.get("usage").map(|u| UsageInfo {
                used: 0,
                size: 0,
                input_tokens: u.get("inputTokens").and_then(Value::as_u64).unwrap_or(0),
                output_tokens: u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0),
                thought_tokens: u.get("thoughtTokens").and_then(Value::as_u64).unwrap_or(0),
            });
            let _ = ev_tx.send_blocking(AgyEvent::PromptFinished {
                turn_id,
                stop_reason,
                usage,
            });
        }
        (PendingRequest::CloseSession, Ok(_)) => {}
        (req, Err(err)) => {
            if err.is_auth_required() {
                let _ = ev_tx.send_blocking(AgyEvent::AuthRequired {
                    message: err.message,
                });
                return;
            }
            let context = match req {
                PendingRequest::Initialize => "Initialize",
                PendingRequest::Authenticate => "Sign in",
                PendingRequest::ListSessions { .. } => "Load history",
                PendingRequest::NewSession => "Start session",
                PendingRequest::LoadSession { .. } => "Open conversation",
                PendingRequest::SetConfigOption {
                    session_id,
                    config_id,
                } => {
                    let _ = ev_tx.send_blocking(AgyEvent::ConfigUpdated {
                        session_id,
                        config_id,
                        config_options: Vec::new(),
                    });
                    "Update option"
                }
                PendingRequest::Prompt { turn_id } => {
                    let _ = ev_tx.send_blocking(AgyEvent::PromptFinished {
                        turn_id,
                        stop_reason: format!("error: {}", err.message),
                        usage: None,
                    });
                    return;
                }
                PendingRequest::CloseSession => return,
            };
            let _ = ev_tx.send_blocking(AgyEvent::RequestError {
                context: context.into(),
                message: err.message,
            });
        }
    }
}
