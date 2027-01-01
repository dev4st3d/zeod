//! Codex's documented app-server protocol over the local CLI's stdio.
//! No network listeners, shell commands, credential reads, or permission grants here.

use std::collections::{HashMap, HashSet};
use std::env;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use serde_json::{Value, json};

use crate::services::agy::protocol::{
    PlanEntry, PlanStatus, SubagentStatus, parse_subagent_model_and_reasoning,
};
use crate::services::elicitation::{
    ElicitationRequest, ElicitationResponse, SelectOption, UserInputRequest,
    codex_user_input_response_json, parse_codex_elicitation, parse_codex_user_input,
};

const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_REASONING_BYTES: usize = 256 * 1024;
const MAX_TOOL_OUTPUT_BYTES: usize = 8 * 1024;
const MAX_TOOL_OUTPUT_LINES: usize = 80;
const MAX_DIFF_PREVIEW_LINES: usize = 24;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const DEMO_USER_AGENT: &str = "zeod-offline-recording-fixture";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CodexAccess {
    #[default]
    ReadOnly,
    WorkspaceWrite,
}

impl CodexAccess {
    fn sandbox(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
        }
    }

    fn turn_policy(self, workspace: &std::path::Path) -> Value {
        match self {
            Self::ReadOnly => json!({"type":"readOnly", "networkAccess":false}),
            Self::WorkspaceWrite => json!({
                "type":"workspaceWrite", "writableRoots":[workspace.to_string_lossy()],
                "networkAccess":false, "excludeTmpdirEnvVar":true, "excludeSlashTmp":true,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexEffort {
    pub(crate) id: String,
    pub(crate) label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexModel {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) efforts: Vec<CodexEffort>,
    pub(crate) default_effort: Option<String>,
    pub(crate) is_default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CodexSelection {
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexThread {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) updated_at: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CodexApprovalPolicy {
    #[default]
    OnRequest,
    Auto,
    Untrusted,
    Never,
}

impl CodexApprovalPolicy {
    pub(crate) const fn as_wire(self) -> &'static str {
        match self {
            Self::OnRequest | Self::Auto => "on-request",
            Self::Untrusted => "untrusted",
            Self::Never => "never",
        }
    }

    fn reviewer(self) -> &'static str {
        match self {
            Self::Auto => "auto_review",
            Self::OnRequest | Self::Untrusted | Self::Never => "user",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::OnRequest => "Ask when needed",
            Self::Auto => "Auto",
            Self::Untrusted => "Ask every time",
            Self::Never => "Never ask",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodexRole {
    User,
    Assistant,
    Progress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexHistoryEntry {
    pub(crate) role: CodexRole,
    pub(crate) text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CodexTurnStatus {
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexImageInput {
    pub(crate) path: Option<PathBuf>,
    pub(crate) mime_type: String,
    pub(crate) base64_data: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CodexUsage {
    pub(crate) used: u64,
    pub(crate) size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodexToolKind {
    Command,
    FileChange,
    Tool,
    WebSearch,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CodexDiffLine {
    Added(String),
    Removed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexEditPreview {
    pub(crate) path: String,
    pub(crate) added: usize,
    pub(crate) removed: usize,
    pub(crate) lines: Vec<CodexDiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexToolInfo {
    pub(crate) id: String,
    pub(crate) kind: CodexToolKind,
    pub(crate) title: String,
    pub(crate) file_path: Option<String>,
    pub(crate) output_preview: Option<String>,
    pub(crate) edit: Option<CodexEditPreview>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexSubagentUpdate {
    pub(crate) id: String,
    pub(crate) role: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) status: SubagentStatus,
    pub(crate) output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexQuickQuestion {
    pub(crate) header: String,
    pub(crate) title: String,
    pub(crate) options: Vec<SelectOption>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CodexApprovalKind {
    Command {
        command: String,
        cwd: Option<String>,
        network_host: Option<String>,
        human_only: bool,
        proposed_execpolicy: Option<Vec<String>>,
        proposed_network_policy: Vec<(String, String)>,
    },
    FileChange {
        grant_root: Option<String>,
    },
    Permissions {
        cwd: String,
        summary: String,
        requested: Value,
    },
    LegacyCommand {
        command: String,
        cwd: String,
    },
    LegacyPatch {
        files: Vec<String>,
        grant_root: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CodexApprovalRequest {
    pub(crate) request_id: Value,
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) reason: Option<String>,
    pub(crate) kind: CodexApprovalKind,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CodexApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptWithExecpolicy(Vec<String>),
    ApplyNetworkPolicy {
        action: String,
        host: String,
    },
    GrantPermissions {
        permissions: Value,
        session_scope: bool,
    },
    Decline,
    Cancel,
}

#[derive(Debug, PartialEq)]
pub(crate) enum CodexEvent {
    Ready,
    ModelsListed(Vec<CodexModel>),
    ModelsFailed(String),
    ThreadsListed(Vec<CodexThread>),
    ThreadsFailed(String),
    HistoryLoaded {
        entries: Vec<CodexHistoryEntry>,
        truncated: bool,
        selection: CodexSelection,
    },
    HistoryFailed(String),
    ThreadOpened(String),
    ReasoningDelta(String),
    ProgressDelta {
        id: String,
        delta: String,
    },
    ProgressComplete {
        id: String,
        text: String,
    },
    PromoteAnswerToProgress,
    MessageDelta(String),
    MessageComplete(String),
    PlanUpdated {
        explanation: Option<String>,
        steps: Vec<PlanEntry>,
    },
    PlanMarkdownDelta {
        id: String,
        delta: String,
    },
    PlanMarkdownComplete {
        id: String,
        text: String,
    },
    SubagentsUpdated(Vec<CodexSubagentUpdate>),
    QuickQuestions(Vec<CodexQuickQuestion>),
    ToolStarted(CodexToolInfo),
    ToolOutputDelta {
        id: String,
        delta: String,
    },
    ToolFinished {
        info: CodexToolInfo,
        failed: bool,
    },
    ApprovalRequested(CodexApprovalRequest),
    UserInputRequested(UserInputRequest),
    ElicitationRequested(ElicitationRequest),
    ServerRequestResolved(Value),
    UsageUpdated(CodexUsage),
    TurnFinished(CodexTurnStatus),
    Error(String),
    Exited(String),
}

#[derive(Clone)]
pub(crate) struct CatalogClient(SyncSender<Input>);

impl CatalogClient {
    // Catalog timeouts must not interrupt an in-flight conversation.
    pub(crate) fn call(&self, method: &'static str, params: Value) -> Option<Value> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0.try_send(Input::Catalog(method, params, tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(20)).ok().flatten()
    }
}

enum Input {
    Servers(Vec<super::capabilities::Server>),
    Catalog(&'static str, Value, SyncSender<Option<Value>>),
    Prompt(
        String,
        Vec<CodexImageInput>,
        Vec<Value>,
        CodexAccess,
        CodexApprovalPolicy,
        CodexSelection,
    ),
    ListModels,
    ListThreads,
    OpenThread(String, CodexAccess),
    NewThread,
    Interrupt,
    RespondApproval(Value, CodexApprovalDecision),
    RespondUserInput(Value, HashMap<String, Vec<String>>),
    RespondElicitation(Value, ElicitationResponse),
    Frame(Value),
    Eof,
    ProtocolError,
    Shutdown,
}

pub(crate) struct CodexWorker {
    tx: SyncSender<Input>,
    rx: Receiver<CodexEvent>,
}

impl CodexWorker {
    #[cfg(test)]
    pub(crate) fn capture_prompts() -> (Self, impl Fn() -> Option<String>) {
        let (tx, commands) = mpsc::sync_channel(16);
        let (_, rx) = async_channel::bounded(1);
        (Self { tx, rx }, move || {
            commands.try_iter().find_map(|command| match command {
                Input::Prompt(text, images, references, ..)
                    if images.is_empty() && references.is_empty() =>
                {
                    Some(text)
                }
                _ => None,
            })
        })
    }

    pub(crate) fn spawn(workspace: PathBuf) -> Result<Self, String> {
        let (tx, commands) = mpsc::sync_channel(64);
        let (events, rx) = async_channel::bounded(256);
        let wire = tx.clone();
        thread::Builder::new()
            .name("zeod-codex-worker".into())
            .spawn(move || {
                if let Err(message) = run(workspace, &wire, &commands, &events) {
                    let _ = events.send_blocking(CodexEvent::Exited(message));
                }
            })
            .map_err(|_| "Could not start the Codex worker. Try reconnecting.".to_owned())?;
        Ok(Self { tx, rx })
    }

    pub(crate) fn set_servers(
        &self,
        servers: Vec<super::capabilities::Server>,
    ) -> Result<(), String> {
        self.send(Input::Servers(servers))
    }
    pub(crate) fn catalog(&self) -> CatalogClient {
        CatalogClient(self.tx.clone())
    }

    pub(crate) fn events(&self) -> Receiver<CodexEvent> {
        self.rx.clone()
    }

    pub(crate) fn send_prompt(
        &self,
        text: String,
        images: Vec<CodexImageInput>,
        references: Vec<Value>,
        access: CodexAccess,
        approval_policy: CodexApprovalPolicy,
        selection: CodexSelection,
    ) -> Result<(), String> {
        if text.trim().is_empty() && images.is_empty() {
            return Err("Enter a message or attach context first.".into());
        }
        if text.len() > MAX_PROMPT_BYTES {
            return Err("Message is too long. Keep it under 64 KiB.".into());
        }
        self.send(Input::Prompt(
            text,
            images,
            references,
            access,
            approval_policy,
            selection,
        ))
    }

    pub(crate) fn respond_approval(
        &self,
        request_id: Value,
        decision: CodexApprovalDecision,
    ) -> Result<(), String> {
        self.send(Input::RespondApproval(request_id, decision))
    }

    pub(crate) fn respond_user_input(
        &self,
        request_id: Value,
        answers: HashMap<String, Vec<String>>,
    ) -> Result<(), String> {
        self.send(Input::RespondUserInput(request_id, answers))
    }

    pub(crate) fn respond_elicitation(
        &self,
        request_id: Value,
        response: ElicitationResponse,
    ) -> Result<(), String> {
        self.send(Input::RespondElicitation(request_id, response))
    }

    pub(crate) fn list_models(&self) -> Result<(), String> {
        self.send(Input::ListModels)
    }

    pub(crate) fn list_threads(&self) -> Result<(), String> {
        self.send(Input::ListThreads)
    }

    pub(crate) fn open_thread(&self, id: String, access: CodexAccess) -> Result<(), String> {
        self.send(Input::OpenThread(id, access))
    }

    pub(crate) fn new_thread(&self) -> Result<(), String> {
        self.send(Input::NewThread)
    }

    pub(crate) fn interrupt(&self) -> Result<(), String> {
        self.send(Input::Interrupt)
    }

    fn send(&self, input: Input) -> Result<(), String> {
        self.tx.try_send(input).map_err(|err| match err {
            TrySendError::Full(_) => "Codex is busy. Try again in a moment.".into(),
            TrySendError::Disconnected(_) => "Codex disconnected. Reconnect and try again.".into(),
        })
    }
}

impl Drop for CodexWorker {
    fn drop(&mut self) {
        // Wake a worker blocked on a full event channel, then wake one waiting for commands.
        self.rx.close();
        let _ = self.tx.try_send(Input::Shutdown);
    }
}

pub(crate) fn binary() -> Option<PathBuf> {
    // Resolve a concrete executable before assigning the child's project cwd.
    #[cfg(windows)]
    let names = ["codex.exe", "codex.cmd"];
    #[cfg(not(windows))]
    let names = ["codex"];
    if let Some(path) = env::var_os("PATH")
        && let Some(found) = env::split_paths(&path)
            .filter(|directory| directory.is_absolute())
            .flat_map(|directory| names.map(|name| directory.join(name)))
            .find(|candidate| candidate.is_file())
    {
        return Some(found);
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA") {
            let npm = PathBuf::from(appdata).join("npm");
            for name in names {
                let candidate = npm.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            let candidate = PathBuf::from(local)
                .join("Programs")
                .join("codex")
                .join("codex.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if let Some(home) = env::var_os("USERPROFILE") {
            let home = PathBuf::from(home);
            for rel in [r".local\bin\codex.exe", r".cargo\bin\codex.exe"] {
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
            let home = PathBuf::from(home);
            for rel in [".local/bin/codex", ".cargo/bin/codex"] {
                let candidate = home.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // EOF lets app-server cancel work and exit normally (including npm's Windows shim).
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            match self.0.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(
    workspace: PathBuf,
    wire: &SyncSender<Input>,
    commands: &mpsc::Receiver<Input>,
    events: &Sender<CodexEvent>,
) -> Result<(), String> {
    let bin = binary().ok_or_else(|| {
        "Codex CLI not found. Install it, run `codex login`, then reopen ZEOD.".to_owned()
    })?;
    let mut cmd = Command::new(bin);
    cmd.arg("app-server")
        .current_dir(&workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Server logs can contain configuration details; they aren't part of the transcript.
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let child = cmd.spawn().map_err(|_| {
        "Could not launch Codex. Check that `codex app-server` runs in a terminal.".to_owned()
    })?;
    let mut proc = Process(child);
    let stdout = proc.0.stdout.take().ok_or("Could not open Codex output.")?;
    let mut stdin = proc.0.stdin.take().ok_or("Could not open Codex input.")?;
    let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(8);
    let writer_wire = wire.clone();
    thread::Builder::new()
        .name("zeod-codex-input".into())
        .spawn(move || {
            while let Ok(frame) = out_rx.recv() {
                if stdin.write_all(&frame).and_then(|_| stdin.flush()).is_err() {
                    let _ = writer_wire.send(Input::Eof);
                    break;
                }
            }
        })
        .map_err(|_| "Could not start the Codex input writer.")?;
    let pipe = wire.clone();
    thread::Builder::new()
        .name("zeod-codex-stdio".into())
        .spawn(move || read_frames(stdout, &pipe))
        .map_err(|_| "Could not start the Codex output reader.")?;

    let mut session = Session::new(PipeWriter(out_tx, Vec::new()), events, workspace);
    session.demo = env::var_os("ZEOD_CODEX_DEMO").is_some_and(|value| value == "1");
    session.request(
        "initialize",
        json!({
            "clientInfo": {"name": "zeod", "title": "ZEOD", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {
                "experimentalApi": true,
                "optOutNotificationMethods": [
                    "item/reasoning/textDelta"
                ]
            }
        }),
        Request::Initialize,
    )?;
    let mut discovered = false;
    loop {
        if events.is_closed() {
            return Ok(());
        }
        // A deadline is only needed for requests and cancellation; a quiet pane doesn't poll.
        let input = if let Some(deadline) = session.deadline() {
            let Some(timeout) = deadline.checked_duration_since(Instant::now()) else {
                return Err(session.timeout());
            };
            match commands.recv_timeout(timeout) {
                Ok(input) => input,
                Err(RecvTimeoutError::Timeout) => return Err(session.timeout()),
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        } else {
            match commands.recv() {
                Ok(input) => input,
                Err(_) => return Ok(()),
            }
        };
        match input {
            Input::Shutdown => return Ok(()),
            Input::Eof => {
                return Err(
                    "Codex exited. Update the CLI or run `codex app-server` to check your setup."
                        .into(),
                );
            }
            Input::ProtocolError => {
                return Err(
                    "Codex returned invalid output. Update the CLI, then reconnect.".into(),
                );
            }
            Input::Prompt(text, images, references, access, approval_policy, selection) => {
                session.references = references;
                session.prompt_with_options(text, images, access, approval_policy, selection)?
            }
            Input::Catalog(method, mut params, reply) => {
                if session.ready && !session.demo {
                    session
                        .catalog_requests
                        .retain(|_, (started, _)| started.elapsed() < Duration::from_secs(21));
                    if matches!(method, "mcpServerStatus/list" | "app/list")
                        && !session.thread_needs_resume
                        && let Some(thread) = &session.thread
                    {
                        params["threadId"] = json!(thread);
                    }
                    let id = session.allocate_id();
                    session.write(json!({"id":id,"method":method,"params":params}))?;
                    session.catalog_requests.insert(id, (Instant::now(), reply));
                }
            }
            Input::Servers(servers) => session.servers = servers,
            Input::ListModels => session.list_models()?,
            Input::ListThreads => session.list_threads()?,
            Input::OpenThread(id, access) => session.open_thread(id, access)?,
            Input::NewThread => session.new_thread()?,
            Input::Interrupt => session.interrupt()?,
            Input::RespondApproval(id, decision) => session.respond_approval(&id, decision)?,
            Input::RespondUserInput(id, answers) => session.respond_user_input(&id, &answers)?,
            Input::RespondElicitation(id, response) => {
                session.respond_elicitation(&id, &response)?
            }
            Input::Frame(frame) => session.receive(&frame)?,
        }
        if session.ready && !discovered {
            discovered = true;
            session.list_models()?;
            session.list_threads()?;
        }
    }
}

// A slow or wedged child cannot block the session supervisor (or the app UI).
struct PipeWriter(SyncSender<Vec<u8>>, Vec<u8>);

impl Write for PipeWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.1.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0
            .try_send(std::mem::take(&mut self.1))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Codex write queue unavailable"))
    }
}

fn read_frames(stream: impl Read, wire: &SyncSender<Input>) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match Read::take(&mut reader, (MAX_FRAME_BYTES + 1) as u64).read_until(b'\n', &mut line) {
            Ok(0) => {
                let _ = wire.send(Input::Eof);
                return;
            }
            Ok(n) if n <= MAX_FRAME_BYTES => match serde_json::from_slice::<Value>(&line) {
                Ok(frame) if frame.is_object() => {
                    if wire.send(Input::Frame(frame)).is_err() {
                        return;
                    }
                }
                _ if line.iter().all(u8::is_ascii_whitespace) => continue,
                _ => break,
            },
            _ => break,
        }
    }
    let _ = wire.send(Input::ProtocolError);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Initialize,
    ModelList,
    ThreadList,
    ThreadRead,
    LegacyHistory,
    HistoryPage,
    ResumeCheck(u64),
    ResumeThread(u64),
    StartThread(u64),
    StartTurn(u64),
    Interrupt(u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CodexMessagePhase {
    #[default]
    Unknown,
    Commentary,
    PartialAnswer,
    FinalAnswer,
}

fn parse_message_phase(raw: Option<&str>) -> CodexMessagePhase {
    match raw {
        Some("commentary") => CodexMessagePhase::Commentary,
        Some("partial_answer") => CodexMessagePhase::PartialAnswer,
        Some("final_answer") => CodexMessagePhase::FinalAnswer,
        _ => CodexMessagePhase::Unknown,
    }
}

#[derive(Clone, Debug)]
enum PendingServerKind {
    CommandApproval { human_only: bool },
    FileChangeApproval,
    PermissionsApproval,
    LegacyApproval,
    UserInput,
    Elicitation,
}

#[derive(Default)]
struct Turn {
    sequence: u64,
    id: Option<String>,
    queued_prompt: Option<(String, Vec<CodexImageInput>)>,
    access: CodexAccess,
    approval_policy: CodexApprovalPolicy,
    selection: CodexSelection,
    interrupt: bool,
    interrupt_deadline: Option<Instant>,
    text: String,
    has_unphased_answer: bool,
    item_phases: HashMap<String, CodexMessagePhase>,
    progress_bytes: usize,
    reasoning_bytes: usize,
    tool_output_bytes: HashMap<String, usize>,
    current_item: Option<(String, usize)>,
}

impl Turn {
    fn item_start(&mut self, item: &str) -> usize {
        if let Some((id, start)) = &self.current_item
            && id == item
        {
            return *start;
        }
        if !self.text.is_empty() {
            self.text.push_str("\n\n");
        }
        let start = self.text.len();
        self.current_item = Some((item.to_owned(), start));
        start
    }

    fn strip_current_item(&mut self, item: &str) -> bool {
        let Some((id, start)) = &self.current_item else {
            return false;
        };
        if id != item {
            return false;
        }
        let cut = *start;
        self.text.truncate(cut);
        while self.text.ends_with("\n\n") {
            self.text.truncate(self.text.len() - 2);
        }
        self.current_item = None;
        if self.text.is_empty() {
            self.has_unphased_answer = false;
        }
        true
    }
}

struct Opening {
    id: String,
    access: CodexAccess,
    paginated: bool,
    selection: CodexSelection,
}

struct Session<'a, W> {
    writer: W,
    events: &'a Sender<CodexEvent>,
    workspace: PathBuf,
    servers: Vec<super::capabilities::Server>,
    references: Vec<Value>,
    next_id: u64,
    pending: HashMap<u64, (Request, Instant)>,
    catalog_requests: HashMap<u64, (Instant, SyncSender<Option<Value>>)>,
    pending_server_requests: Vec<(Value, PendingServerKind)>,
    ready: bool,
    demo: bool,
    thread: Option<String>,
    thread_access: CodexAccess,
    thread_needs_resume: bool,
    turn: Option<Turn>,
    last_turn_id: Option<String>,
    models: Vec<CodexModel>,
    model_pages: usize,
    listed_threads: HashSet<String>,
    opening: Option<Opening>,
}

impl<'a, W: Write> Session<'a, W> {
    fn new(writer: W, events: &'a Sender<CodexEvent>, workspace: PathBuf) -> Self {
        Self {
            writer,
            events,
            workspace,
            servers: vec![],
            references: Vec::new(),
            next_id: 0,
            pending: HashMap::new(),
            catalog_requests: HashMap::new(),
            pending_server_requests: Vec::new(),
            ready: false,
            demo: false,
            thread: None,
            thread_access: CodexAccess::ReadOnly,
            thread_needs_resume: false,
            turn: None,
            last_turn_id: None,
            models: Vec::new(),
            model_pages: 0,
            listed_threads: HashSet::new(),
            opening: None,
        }
    }

    fn effective_approval_policy(&self, policy: CodexApprovalPolicy) -> CodexApprovalPolicy {
        if self.demo {
            CodexApprovalPolicy::Never
        } else {
            policy
        }
    }

    fn emit(&self, event: CodexEvent) -> Result<(), String> {
        self.events
            .send_blocking(event)
            .map_err(|_| "Codex pane closed.".into())
    }

    fn write(&mut self, frame: Value) -> Result<(), String> {
        write_frame(&mut self.writer, &frame)
            .map_err(|_| "Codex stopped accepting messages. Reconnect and try again.".into())
    }

    fn allocate_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn request(&mut self, method: &str, params: Value, request: Request) -> Result<u64, String> {
        let id = self.allocate_id();
        self.write(json!({"id":id, "method":method, "params":params}))?;
        self.pending
            .insert(id, (request, Instant::now() + REQUEST_TIMEOUT));
        Ok(id)
    }

    fn deadline(&self) -> Option<Instant> {
        self.pending
            .values()
            .map(|(_, at)| *at)
            .chain(self.turn.as_ref().and_then(|turn| turn.interrupt_deadline))
            .min()
    }

    fn timeout(&self) -> String {
        if self.ready {
            "Codex didn't respond in time. Reconnect and try again.".into()
        } else {
            "Codex didn't start in time. Check the CLI installation and reconnect.".into()
        }
    }

    #[cfg(test)]
    fn prompt(&mut self, text: String) -> Result<(), String> {
        self.prompt_with_access(text, CodexAccess::ReadOnly)
    }

    #[cfg(test)]
    fn prompt_with_access(&mut self, text: String, access: CodexAccess) -> Result<(), String> {
        self.prompt_with_selection(text, Vec::new(), access, CodexSelection::default())
    }

    #[cfg(test)]
    fn prompt_with_selection(
        &mut self,
        text: String,
        images: Vec<CodexImageInput>,
        access: CodexAccess,
        selection: CodexSelection,
    ) -> Result<(), String> {
        self.prompt_with_options(
            text,
            images,
            access,
            CodexApprovalPolicy::default(),
            selection,
        )
    }

    fn prompt_with_options(
        &mut self,
        text: String,
        images: Vec<CodexImageInput>,
        access: CodexAccess,
        approval_policy: CodexApprovalPolicy,
        selection: CodexSelection,
    ) -> Result<(), String> {
        if self.turn.is_some() {
            return self.emit(CodexEvent::Error(
                "Wait for Codex to be ready before sending.".into(),
            ));
        }
        if !self.ready || self.opening.is_some() {
            return self.emit(CodexEvent::TurnFinished(CodexTurnStatus::Failed(
                "Wait for Codex or history to finish loading, then retry.".into(),
            )));
        }
        if self.demo && access != CodexAccess::ReadOnly {
            return self.emit(CodexEvent::TurnFinished(CodexTurnStatus::Failed(
                "The offline demo is read-only.".into(),
            )));
        }
        if self.thread.is_some() && self.thread_access != access {
            return self.emit(CodexEvent::TurnFinished(CodexTurnStatus::Failed(
                "Start a new chat to change Codex access.".into(),
            )));
        }
        // Only the server's advertised catalog is eligible for explicit selections.
        if !valid_selection(&self.models, &selection) {
            return self.emit(CodexEvent::TurnFinished(CodexTurnStatus::Failed("That model or effort is not in the current Codex catalog. Refresh it and choose again.".into())));
        }
        let policy = self.effective_approval_policy(approval_policy);
        let sequence = self.next_id + 1;
        self.turn = Some(Turn {
            sequence,
            access,
            approval_policy: policy,
            selection: selection.clone(),
            queued_prompt: Some((text, images)),
            ..Turn::default()
        });
        if let Some(thread_id) = self.thread.as_deref() {
            if self.thread_needs_resume {
                let params = json!({"threadId":thread_id,"includeTurns":false});
                self.request("thread/read", params, Request::ResumeCheck(sequence))?;
                Ok(())
            } else {
                self.start_turn()
            }
        } else {
            self.request(
                "thread/start",
                json!({
                    "cwd":self.workspace.to_string_lossy(),
                    "sandbox":access.sandbox(), "approvalPolicy":policy.as_wire(), "ephemeral":false,
                    "approvalsReviewer":policy.reviewer(),
                    "model":selection.model,
                    "config":self.thread_config(),
                }),
                Request::StartThread(sequence),
            )?;
            Ok(())
        }
    }

    fn thread_config(&self) -> Value {
        let mut config = json!({"sandbox_workspace_write":{"network_access":false,"exclude_tmpdir_env_var":true,"exclude_slash_tmp":true}});
        for server in &self.servers {
            config["mcp_servers"][&server.name] = server.codex();
        }
        config
    }
    fn start_turn(&mut self) -> Result<(), String> {
        let thread_id = self
            .thread
            .as_deref()
            .ok_or("Codex did not provide a thread ID.")?;
        let Some(turn) = self.turn.as_mut() else {
            return Ok(());
        };
        let Some((text, images)) = turn.queued_prompt.take() else {
            return Ok(());
        };
        let sequence = turn.sequence;
        let mut input = Vec::with_capacity(images.len() + 1);
        if !text.is_empty() {
            input.push(json!({"type": "text", "text": text}));
        }
        input.append(&mut self.references);
        for img in images {
            if let Some(path) = img.path {
                input.push(json!({"type": "localImage", "path": path.to_string_lossy()}));
            } else {
                input.push(json!({
                    "type": "image",
                    "url": format!("data:{};base64,{}", img.mime_type, img.base64_data),
                }));
            }
        }
        let params = json!({
            "threadId":thread_id, "input":input,
            "approvalPolicy":turn.approval_policy.as_wire(),
            "approvalsReviewer":turn.approval_policy.reviewer(),
            "sandboxPolicy":turn.access.turn_policy(&self.workspace),
            "model":turn.selection.model, "effort":turn.selection.effort,
        });
        self.request("turn/start", params, Request::StartTurn(sequence))?;
        Ok(())
    }

    fn new_thread(&mut self) -> Result<(), String> {
        if self.turn.is_some() || self.opening.is_some() {
            return self.emit(CodexEvent::Error(
                "Wait for the current reply or history load before starting a new chat.".into(),
            ));
        }
        self.cancel_pending_server_requests()?;
        if let Some(thread_id) = self.thread.take()
            && !self.thread_needs_resume
        {
            self.unsubscribe(&thread_id)?;
        }
        self.thread_needs_resume = false;
        self.last_turn_id = None;
        Ok(())
    }

    fn list_models(&mut self) -> Result<(), String> {
        if self.pending.values().any(|(r, _)| *r == Request::ModelList) {
            return Ok(());
        }
        self.models.clear();
        self.model_pages = 0;
        self.request(
            "model/list",
            json!({"limit":100,"includeHidden":false}),
            Request::ModelList,
        )?;
        Ok(())
    }

    fn receive_models(&mut self, result: &Value) -> Result<(), String> {
        let Some(data) = result["data"].as_array() else {
            return self.emit(CodexEvent::ModelsFailed(
                "Codex returned no model catalog.".into(),
            ));
        };
        for model in data.iter().filter_map(parse_model) {
            if !self.models.iter().any(|m| m.id == model.id) {
                self.models.push(model);
            }
        }
        self.model_pages += 1;
        if let Some(cursor) = result["nextCursor"]
            .as_str()
            .filter(|_| self.model_pages < 4)
        {
            self.request(
                "model/list",
                json!({"limit":100,"includeHidden":false,"cursor":cursor}),
                Request::ModelList,
            )?;
            return Ok(());
        }
        self.emit(CodexEvent::ModelsListed(self.models.clone()))
    }

    fn list_threads(&mut self) -> Result<(), String> {
        if self
            .pending
            .values()
            .any(|(r, _)| *r == Request::ThreadList)
        {
            return Ok(());
        }
        self.request(
            "thread/list",
            json!({
                "cwd":self.workspace.to_string_lossy(), "limit":100,
                "sortKey":"updated_at", "archived":false, "currentAccountOnly":true,
            "sourceKinds":["cli","vscode","appServer","exec"],
            }),
            Request::ThreadList,
        )?;
        Ok(())
    }

    fn receive_threads(&mut self, result: &Value) -> Result<(), String> {
        let Some(data) = result["data"].as_array() else {
            return self.emit(CodexEvent::ThreadsFailed(
                "Codex returned an incomplete history list.".into(),
            ));
        };
        let threads: Vec<_> = data
            .iter()
            .filter(|thread| project_thread(thread, &self.workspace))
            .filter_map(parse_thread)
            .take(100)
            .collect();
        self.listed_threads = threads.iter().map(|thread| thread.id.clone()).collect();
        self.emit(CodexEvent::ThreadsListed(threads))
    }

    fn open_thread(&mut self, id: String, access: CodexAccess) -> Result<(), String> {
        if !self.ready || self.turn.is_some() || self.opening.is_some() {
            return self.emit(CodexEvent::HistoryFailed(
                "Wait for the current activity before opening another chat.".into(),
            ));
        }
        if !self.listed_threads.contains(&id) {
            return self.emit(CodexEvent::HistoryFailed(
                "Refresh the project history and choose one of its chats.".into(),
            ));
        }
        if self.demo && access != CodexAccess::ReadOnly {
            return self.emit(CodexEvent::HistoryFailed(
                "The offline demo is read-only.".into(),
            ));
        }
        self.request(
            "thread/read",
            json!({"threadId":id, "includeTurns":false}),
            Request::ThreadRead,
        )?;
        self.opening = Some(Opening {
            id,
            access,
            paginated: false,
            selection: CodexSelection::default(),
        });
        Ok(())
    }

    fn receive_thread_read(&mut self, result: &Value) -> Result<(), String> {
        let Some(opening) = self.opening.as_mut() else {
            return Ok(());
        };
        let thread = &result["thread"];
        if thread["id"].as_str() != Some(&opening.id) || !project_thread(thread, &self.workspace) {
            return self.history_failed("That chat does not belong to this project.".into());
        }
        opening.paginated = thread["historyMode"].as_str() == Some("paginated");
        opening.selection = thread_selection(thread);
        if opening.paginated {
            let params =
                json!({"threadId":opening.id,"limit":40,"sortDirection":"desc","itemsView":"full"});
            self.request("thread/turns/list", params, Request::HistoryPage)?;
        } else {
            let params = json!({"threadId":opening.id,"includeTurns":true});
            self.request("thread/read", params, Request::LegacyHistory)?;
        }
        Ok(())
    }

    fn receive_legacy_history(&mut self, result: &Value) -> Result<(), String> {
        let Some(opening) = self.opening.as_ref() else {
            return Ok(());
        };
        let thread = &result["thread"];
        if thread["id"].as_str() != Some(&opening.id) || !project_thread(thread, &self.workspace) {
            return self.history_failed("That chat no longer belongs to this project.".into());
        }
        let Some(turns) = thread["turns"].as_array() else {
            return self.history_failed("Codex could not return the conversation turns.".into());
        };
        let (entries, truncated) = history_entries(turns.iter().rev());
        self.finish_history(entries, truncated)
    }

    // Viewing history performs no resume. Only a user-initiated send can load a
    // conversation and start a turn, after verifying its project again.
    fn check_resume(&mut self, sequence: u64, result: &Value) -> Result<(), String> {
        let (Some(turn), Some(thread_id)) = (
            self.turn.as_ref().filter(|turn| turn.sequence == sequence),
            self.thread.as_deref(),
        ) else {
            return Ok(());
        };
        let thread = &result["thread"];
        if thread["id"].as_str() != Some(thread_id) || !project_thread(thread, &self.workspace) {
            return self.finish(CodexTurnStatus::Failed(
                "That chat no longer belongs to this project.".into(),
            ));
        }
        if thread["status"]["type"].as_str() == Some("active") {
            return self.finish(CodexTurnStatus::Failed("That chat has an active reply in another Codex client. Wait until it stops, then retry.".into()));
        }
        let params = json!({
            "threadId":thread_id, "cwd":self.workspace.to_string_lossy(),
            "sandbox":turn.access.sandbox(), "approvalPolicy":turn.approval_policy.as_wire(),
            "approvalsReviewer":turn.approval_policy.reviewer(),
            "excludeTurns":true,
            "model":turn.selection.model,
            "config":self.thread_config(),
        });
        self.request("thread/resume", params, Request::ResumeThread(sequence))?;
        Ok(())
    }

    fn resume_for_turn(&mut self, sequence: u64, result: &Value) -> Result<(), String> {
        let thread = &result["thread"];
        let id = thread["id"].as_str();
        let Some(_turn) = self.turn.as_ref().filter(|turn| turn.sequence == sequence) else {
            if let Some(id) = id
                && self.thread.as_deref() != Some(id)
            {
                return self.unsubscribe(id);
            }
            return Ok(());
        };
        if id.is_none() || id != self.thread.as_deref() || !project_thread(thread, &self.workspace)
        {
            if let Some(id) = id {
                self.unsubscribe(id)?;
            }
            return self.finish(CodexTurnStatus::Failed(
                "Codex could not safely resume this project chat.".into(),
            ));
        }
        if thread["status"]["type"].as_str() == Some("active") {
            return self.finish(CodexTurnStatus::Failed(
                "That chat already has an active reply. Wait until it stops, then retry.".into(),
            ));
        }
        self.thread_needs_resume = false;
        self.start_turn()
    }

    fn receive_history_page(&mut self, result: &Value) -> Result<(), String> {
        let Some(turns) = result["data"].as_array() else {
            return self.history_failed("Codex returned an incomplete history page.".into());
        };
        let (entries, truncated) = history_entries(turns.iter());
        self.finish_history(entries, truncated || result["nextCursor"].is_string())
    }

    fn finish_history(
        &mut self,
        entries: Vec<CodexHistoryEntry>,
        truncated: bool,
    ) -> Result<(), String> {
        let Some(opening) = self.opening.take() else {
            return Ok(());
        };
        if let Some(old) = self.thread.take()
            && !self.thread_needs_resume
        {
            self.unsubscribe(&old)?;
        }
        self.thread = Some(opening.id);
        self.thread_access = opening.access;
        self.thread_needs_resume = true;
        self.last_turn_id = None;
        self.emit(CodexEvent::HistoryLoaded {
            entries,
            truncated,
            selection: opening.selection,
        })
    }

    fn history_failed(&mut self, message: String) -> Result<(), String> {
        self.opening = None;
        self.emit(CodexEvent::HistoryFailed(message))
    }

    fn unsubscribe(&mut self, thread_id: &str) -> Result<(), String> {
        // Older app-server versions may not implement unsubscribe; deliberately don't wait.
        let id = self.allocate_id();
        self.write(json!({"id":id, "method":"thread/unsubscribe", "params":{"threadId":thread_id}}))
    }

    fn interrupt(&mut self) -> Result<(), String> {
        self.cancel_pending_server_requests()?;
        let Some(turn) = self.turn.as_mut() else {
            return Ok(());
        };
        if turn.queued_prompt.is_some() {
            // Avoid submitting a queued prompt at all if Stop wins the start-thread race.
            return self.finish(CodexTurnStatus::Cancelled);
        }
        turn.interrupt = true;
        self.send_interrupt()
    }

    fn cancel_pending_server_requests(&mut self) -> Result<(), String> {
        let drained = std::mem::take(&mut self.pending_server_requests);
        for (id, kind) in drained {
            let frame = match kind {
                PendingServerKind::CommandApproval { .. }
                | PendingServerKind::FileChangeApproval => {
                    json!({"id": id, "result": {"decision": "cancel"}})
                }
                PendingServerKind::PermissionsApproval => {
                    json!({"id": id, "result": {"permissions": {}, "scope": "turn"}})
                }
                PendingServerKind::LegacyApproval => {
                    json!({"id": id, "result": {"decision": "abort"}})
                }
                PendingServerKind::UserInput => json!({"id": id, "result": {"answers": {}}}),
                PendingServerKind::Elicitation => ElicitationResponse::Cancel.to_codex_json(&id),
            };
            self.write(frame)?;
        }
        Ok(())
    }

    fn take_pending_server_request(&mut self, id: &Value) -> Option<PendingServerKind> {
        let pos = self
            .pending_server_requests
            .iter()
            .position(|(req_id, _)| req_id == id)?;
        Some(self.pending_server_requests.remove(pos).1)
    }

    fn respond_approval(
        &mut self,
        id: &Value,
        decision: CodexApprovalDecision,
    ) -> Result<(), String> {
        let Some(kind) = self.take_pending_server_request(id) else {
            return Ok(());
        };
        let frame = approval_response_json(id, &kind, decision);
        self.write(frame)
    }

    fn respond_user_input(
        &mut self,
        id: &Value,
        answers: &HashMap<String, Vec<String>>,
    ) -> Result<(), String> {
        let Some(PendingServerKind::UserInput) = self.take_pending_server_request(id) else {
            return Ok(());
        };
        self.write(codex_user_input_response_json(id, answers))
    }

    fn respond_elicitation(
        &mut self,
        id: &Value,
        response: &ElicitationResponse,
    ) -> Result<(), String> {
        let Some(PendingServerKind::Elicitation) = self.take_pending_server_request(id) else {
            return Ok(());
        };
        self.write(response.to_codex_json(id))
    }

    fn handle_server_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Result<(), String> {
        if self.demo {
            return self.write(deny_request(id, method));
        }
        let policy_never = self
            .turn
            .as_ref()
            .is_some_and(|t| t.approval_policy == CodexApprovalPolicy::Never);
        match method {
            "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "execCommandApproval"
            | "applyPatchApproval" => {
                if policy_never {
                    return self.write(deny_request(id, method));
                }
                if let Some((req, kind)) =
                    parse_approval_request(id.clone(), method, params, &self.workspace)
                {
                    self.pending_server_requests.push((id.clone(), kind));
                    return self.emit(CodexEvent::ApprovalRequested(req));
                }
                self.write(deny_request(id, method))
            }
            "item/tool/requestUserInput" => {
                if let Some(req) = parse_codex_user_input(id.clone(), params) {
                    self.pending_server_requests
                        .push((id.clone(), PendingServerKind::UserInput));
                    return self.emit(CodexEvent::UserInputRequested(req));
                }
                self.write(deny_request(id, method))
            }
            "mcpServer/elicitation/request" => {
                if let Some(req) = parse_codex_elicitation(id.clone(), params) {
                    self.pending_server_requests
                        .push((id.clone(), PendingServerKind::Elicitation));
                    return self.emit(CodexEvent::ElicitationRequested(req));
                }
                self.write(deny_request(id, method))
            }
            _ => self.write(deny_request(id, method)),
        }
    }

    fn send_interrupt(&mut self) -> Result<(), String> {
        let Some(turn) = self.turn.as_mut() else {
            return Ok(());
        };
        if !turn.interrupt || turn.interrupt_deadline.is_some() {
            return Ok(());
        }
        let (Some(thread_id), Some(turn_id)) = (self.thread.as_deref(), turn.id.as_deref()) else {
            return Ok(());
        };
        let sequence = turn.sequence;
        let params = json!({"threadId":thread_id, "turnId":turn_id});
        turn.interrupt_deadline = Some(Instant::now() + STOP_TIMEOUT);
        self.request("turn/interrupt", params, Request::Interrupt(sequence))?;
        Ok(())
    }

    fn finish(&mut self, status: CodexTurnStatus) -> Result<(), String> {
        self.cancel_pending_server_requests()?;
        let Some(turn) = self.turn.take() else {
            return Ok(());
        };
        self.last_turn_id = turn.id;
        self.pending.retain(|_, (request, _)| {
            !matches!(request, Request::StartTurn(seq) | Request::Interrupt(seq) if *seq == turn.sequence)
        });
        if !turn.text.is_empty() {
            self.emit(CodexEvent::MessageComplete(turn.text))?;
        }
        self.emit(CodexEvent::TurnFinished(status))
    }

    fn receive(&mut self, frame: &Value) -> Result<(), String> {
        if let Some(method) = frame["method"].as_str() {
            if let Some(id) = frame.get("id") {
                return self.handle_server_request(id, method, &frame["params"]);
            }
            return self.notification(method, &frame["params"]);
        }
        let Some(id) = frame["id"].as_u64() else {
            return Ok(());
        };
        if let Some((_, reply)) = self.catalog_requests.remove(&id) {
            let _ = reply.try_send(frame.get("result").cloned());
            return Ok(());
        }
        let Some((request, _)) = self.pending.remove(&id) else {
            return Ok(());
        };
        if let Some(error) = frame.get("error") {
            let message = failure_message(error);
            return match request {
                Request::Initialize => Err(message),
                Request::ModelList => self.emit(CodexEvent::ModelsFailed(message)),
                Request::ThreadList => self.emit(CodexEvent::ThreadsFailed(message)),
                Request::ThreadRead | Request::LegacyHistory | Request::HistoryPage => {
                    self.history_failed(message)
                }
                Request::StartThread(sequence)
                | Request::StartTurn(sequence)
                | Request::ResumeCheck(sequence)
                | Request::ResumeThread(sequence) => {
                    if self
                        .turn
                        .as_ref()
                        .is_some_and(|turn| turn.sequence == sequence)
                    {
                        self.finish(CodexTurnStatus::Failed(message))?;
                    }
                    Ok(())
                }
                Request::Interrupt(sequence) => {
                    if let Some(turn) = self.turn.as_mut().filter(|turn| turn.sequence == sequence)
                    {
                        turn.interrupt_deadline = None;
                        turn.interrupt = false;
                        self.emit(CodexEvent::Error(
                            "Codex could not stop this reply. Try Stop again.".into(),
                        ))?;
                    }
                    Ok(())
                }
            };
        }
        let result = &frame["result"];
        match request {
            Request::Initialize => {
                if !result.is_object() {
                    return Err(
                        "Codex returned an incomplete handshake. Update the CLI, then reconnect."
                            .into(),
                    );
                }
                // A labeled recording never sends a prompt to a real Codex process.
                let fixture = result["userAgent"].as_str() == Some(DEMO_USER_AGENT);
                if fixture != self.demo {
                    return Err(if self.demo {
                        "Offline demo mode needs the ZEOD recording fixture, not the real Codex CLI."
                    } else {
                        "The offline recording fixture is on PATH. Use the installed Codex CLI for a real session."
                    }.into());
                }
                self.write(json!({"method":"initialized", "params":{}}))?;
                self.ready = true;
                self.emit(CodexEvent::Ready)
            }
            Request::ModelList => self.receive_models(result),
            Request::ThreadList => self.receive_threads(result),
            Request::ThreadRead => self.receive_thread_read(result),
            Request::LegacyHistory => self.receive_legacy_history(result),
            Request::ResumeCheck(sequence) => self.check_resume(sequence, result),
            Request::ResumeThread(sequence) => self.resume_for_turn(sequence, result),
            Request::HistoryPage => self.receive_history_page(result),
            Request::StartThread(sequence) => {
                let id = result["thread"]["id"]
                    .as_str()
                    .ok_or("Codex did not provide a thread ID. Update the CLI.")?;
                let Some(turn) = self.turn.as_ref().filter(|turn| turn.sequence == sequence) else {
                    return self.unsubscribe(id);
                };
                self.thread_access = turn.access;
                self.thread = Some(id.into());
                self.thread_needs_resume = false;
                self.emit(CodexEvent::ThreadOpened(id.into()))?;
                self.start_turn()
            }
            Request::StartTurn(sequence) => {
                if let Some(turn) = self.turn.as_mut().filter(|turn| turn.sequence == sequence) {
                    let id = result["turn"]["id"]
                        .as_str()
                        .ok_or("Codex did not provide a turn ID. Update the CLI.")?;
                    turn.id = Some(id.into());
                    self.send_interrupt()?;
                }
                Ok(())
            }
            Request::Interrupt(_) => Ok(()),
        }
    }

    fn notification(&mut self, method: &str, params: &Value) -> Result<(), String> {
        let Some(thread) = self.thread.as_deref() else {
            return Ok(());
        };
        if params["threadId"].as_str() != Some(thread) {
            return Ok(());
        }
        if method == "thread/tokenUsage/updated" {
            if let Some(usage) = parse_token_usage(params) {
                self.emit(CodexEvent::UsageUpdated(usage))?;
            }
            return Ok(());
        }
        if method == "serverRequest/resolved" {
            if let Some(req_id) = params.get("requestId").filter(|v| !v.is_null()) {
                self.take_pending_server_request(req_id);
                self.emit(CodexEvent::ServerRequestResolved(req_id.clone()))?;
            }
            return Ok(());
        }
        let Some(turn) = self.turn.as_mut() else {
            return Ok(());
        };
        let id = params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str());
        if id.is_none()
            || id == self.last_turn_id.as_deref()
            || turn.id.as_deref().is_some_and(|known| Some(known) != id)
        {
            return Ok(());
        }
        if turn.id.is_none() {
            if method != "turn/started" {
                return Ok(());
            }
            turn.id = id.map(str::to_owned);
        }
        match method {
            "item/reasoning/summaryPartAdded" => {
                if turn.reasoning_bytes > 0 && turn.reasoning_bytes + 2 <= MAX_REASONING_BYTES {
                    turn.reasoning_bytes += 2;
                    self.emit(CodexEvent::ReasoningDelta("\n\n".into()))?;
                }
            }
            "item/reasoning/summaryTextDelta" => {
                if let Some(delta) = params["delta"].as_str()
                    && !delta.is_empty()
                    && turn.reasoning_bytes < MAX_REASONING_BYTES
                {
                    let remaining = MAX_REASONING_BYTES - turn.reasoning_bytes;
                    let chunk = truncate_utf8(delta, remaining);
                    if !chunk.is_empty() {
                        turn.reasoning_bytes += chunk.len();
                        self.emit(CodexEvent::ReasoningDelta(chunk.to_owned()))?;
                    }
                }
            }
            "turn/plan/updated" => {
                let (explanation, steps) = parse_plan_update(params);
                self.emit(CodexEvent::PlanUpdated { explanation, steps })?;
            }
            "item/plan/delta" => {
                if let (Some(item_id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                    && !delta.is_empty()
                {
                    self.emit(CodexEvent::PlanMarkdownDelta {
                        id: item_id.to_owned(),
                        delta: delta.to_owned(),
                    })?;
                }
            }
            "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta"
            | "command/exec/outputDelta" => {
                if let (Some(item_id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                    && !delta.is_empty()
                {
                    let used = turn
                        .tool_output_bytes
                        .entry(item_id.to_owned())
                        .or_insert(0);
                    if *used < MAX_TOOL_OUTPUT_BYTES {
                        let remaining = MAX_TOOL_OUTPUT_BYTES - *used;
                        let chunk = truncate_utf8(delta, remaining);
                        if !chunk.is_empty() {
                            *used += chunk.len();
                            self.emit(CodexEvent::ToolOutputDelta {
                                id: item_id.to_owned(),
                                delta: chunk.to_owned(),
                            })?;
                        }
                    }
                }
            }
            "item/agentMessage/delta" => {
                let (Some(item), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                else {
                    return Ok(());
                };
                let phase = turn
                    .item_phases
                    .get(item)
                    .copied()
                    .unwrap_or(CodexMessagePhase::Unknown);
                if phase == CodexMessagePhase::Commentary {
                    if turn.progress_bytes.saturating_add(delta.len()) <= MAX_RESPONSE_BYTES {
                        turn.progress_bytes += delta.len();
                        self.emit(CodexEvent::ProgressDelta {
                            id: item.to_owned(),
                            delta: delta.to_owned(),
                        })?;
                    }
                } else {
                    let before = turn.text.len();
                    if before.saturating_add(delta.len()).saturating_add(2) > MAX_RESPONSE_BYTES {
                        return Err("Codex exceeded the response size limit. Reconnect and ask for a shorter reply.".into());
                    }
                    if phase == CodexMessagePhase::Unknown {
                        turn.has_unphased_answer = true;
                    }
                    turn.item_start(item);
                    turn.text.push_str(delta);
                    let added = turn.text[before..].to_owned();
                    self.emit(CodexEvent::MessageDelta(added))?;
                }
            }
            "item/started" | "item/completed" => {
                let item = &params["item"];
                let (Some(id), Some(kind)) = (item["id"].as_str(), item["type"].as_str()) else {
                    return Ok(());
                };
                if kind == "agentMessage" {
                    let wire_phase = parse_message_phase(item["phase"].as_str());
                    if method == "item/started" {
                        if wire_phase != CodexMessagePhase::Unknown {
                            turn.item_phases.insert(id.to_owned(), wire_phase);
                        }
                    } else {
                        let effective_phase = if wire_phase != CodexMessagePhase::Unknown {
                            turn.item_phases.insert(id.to_owned(), wire_phase);
                            wire_phase
                        } else {
                            turn.item_phases
                                .get(id)
                                .copied()
                                .unwrap_or(CodexMessagePhase::Unknown)
                        };
                        let questions = parse_quick_questions(item);
                        if let Some(text) = item["text"].as_str() {
                            if effective_phase == CodexMessagePhase::Commentary {
                                let stripped = turn.strip_current_item(id);
                                let updated_answer = stripped.then(|| turn.text.clone());
                                if let Some(ans) = updated_answer {
                                    self.emit(CodexEvent::MessageComplete(ans))?;
                                }
                                if !text.is_empty() {
                                    self.emit(CodexEvent::ProgressComplete {
                                        id: id.to_owned(),
                                        text: text.to_owned(),
                                    })?;
                                }
                            } else {
                                let start = turn.item_start(id);
                                if start.saturating_add(text.len()) > MAX_RESPONSE_BYTES {
                                    return Err("Codex exceeded the response size limit. Reconnect and ask for a shorter reply.".into());
                                }
                                if effective_phase == CodexMessagePhase::Unknown {
                                    turn.has_unphased_answer = true;
                                }
                                if text != &turn.text[start..] {
                                    turn.text.truncate(start);
                                    turn.text.push_str(text);
                                    let current = turn.text.clone();
                                    self.emit(CodexEvent::MessageComplete(current))?;
                                }
                            }
                        }
                        if !questions.is_empty() {
                            self.emit(CodexEvent::QuickQuestions(questions))?;
                        }
                    }
                } else if kind == "plan" {
                    if method == "item/completed"
                        && let Some(text) = item["text"].as_str()
                        && !text.trim().is_empty()
                    {
                        self.emit(CodexEvent::PlanMarkdownComplete {
                            id: id.to_owned(),
                            text: text.to_owned(),
                        })?;
                    }
                } else if method == "item/completed"
                    && kind == "reasoning"
                    && turn.reasoning_bytes == 0
                {
                    if let Some(summary) = extract_reasoning_summary(item) {
                        let chunk = truncate_utf8(&summary, MAX_REASONING_BYTES);
                        if !chunk.is_empty() {
                            turn.reasoning_bytes += chunk.len();
                            self.emit(CodexEvent::ReasoningDelta(chunk.to_owned()))?;
                        }
                    }
                } else if kind == "subAgentActivity" {
                    if let Some(update) = parse_subagent_activity(item) {
                        self.emit(CodexEvent::SubagentsUpdated(vec![update]))?;
                    }
                } else if let Some(info) = parse_tool_info(id, kind, item, &self.workspace) {
                    let promote_progress = method == "item/started"
                        && turn.has_unphased_answer
                        && !turn.text.trim().is_empty();
                    if promote_progress {
                        turn.text.clear();
                        turn.current_item = None;
                        turn.has_unphased_answer = false;
                    }
                    let subagent_updates = if kind == "collabAgentToolCall" {
                        parse_collab_subagents(item, method == "item/completed")
                    } else {
                        Vec::new()
                    };
                    if promote_progress {
                        self.emit(CodexEvent::PromoteAnswerToProgress)?;
                    }
                    if !subagent_updates.is_empty() {
                        self.emit(CodexEvent::SubagentsUpdated(subagent_updates))?;
                    }
                    let event = if method == "item/started" {
                        CodexEvent::ToolStarted(info)
                    } else {
                        let failed = matches!(
                            item["status"].as_str(),
                            Some("failed" | "declined" | "cancelled" | "interrupted")
                        ) || item["exitCode"].as_i64().is_some_and(|code| code != 0);
                        CodexEvent::ToolFinished { info, failed }
                    };
                    self.emit(event)?;
                }
            }
            "turn/completed" => {
                let status = match params["turn"]["status"].as_str() {
                    Some("completed") => CodexTurnStatus::Completed,
                    Some("interrupted") => CodexTurnStatus::Cancelled,
                    _ => CodexTurnStatus::Failed(failure_message(&params["turn"]["error"])),
                };
                return self.finish(status);
            }
            _ => {}
        }
        self.send_interrupt()
    }
}

fn parse_model(value: &Value) -> Option<CodexModel> {
    if value["hidden"].as_bool() == Some(true) {
        return None;
    }
    let id = value["model"]
        .as_str()
        .or_else(|| value["id"].as_str())?
        .to_owned();
    let label = value["displayName"].as_str().unwrap_or(&id).to_owned();
    let efforts = value["supportedReasoningEfforts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let raw = entry["reasoningEffort"].as_str()?;
            let mut label = raw.to_owned();
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            Some(CodexEffort {
                id: raw.to_owned(),
                label,
            })
        })
        .collect();
    Some(CodexModel {
        id,
        label,
        efforts,
        default_effort: value["defaultReasoningEffort"].as_str().map(str::to_owned),
        is_default: value["isDefault"].as_bool().unwrap_or(false),
    })
}

fn valid_selection(models: &[CodexModel], selection: &CodexSelection) -> bool {
    match selection.model.as_deref() {
        None => selection.effort.is_none(),
        Some(id) => models
            .iter()
            .find(|model| model.id == id)
            .is_some_and(|model| {
                selection
                    .effort
                    .as_deref()
                    .is_none_or(|effort| model.efforts.iter().any(|choice| choice.id == effort))
            }),
    }
}

fn project_thread(value: &Value, workspace: &Path) -> bool {
    if value["parentThreadId"].as_str().is_some() || value["agentRole"].as_str().is_some() {
        return false;
    }
    value["cwd"].as_str().is_some_and(|cwd| {
        let cwd = Path::new(cwd);
        cwd == workspace
            || (cwd.is_absolute()
                && workspace.is_absolute()
                && cwd
                    .canonicalize()
                    .ok()
                    .zip(workspace.canonicalize().ok())
                    .is_some_and(|(a, b)| a == b))
    })
}

fn thread_selection(thread: &Value) -> CodexSelection {
    CodexSelection {
        model: thread["model"].as_str().map(str::to_owned),
        effort: thread["reasoningEffort"].as_str().map(str::to_owned),
    }
}

fn parse_thread(value: &Value) -> Option<CodexThread> {
    let id = value["id"].as_str()?.to_owned();
    let title = value["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            value["preview"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
        })
        .unwrap_or("Untitled chat");
    let title: String = title
        .chars()
        .take(160)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    Some(CodexThread {
        id,
        title,
        updated_at: value["updatedAt"].as_i64().unwrap_or(0),
    })
}

// Iterate the latest turns first, retaining only public conversation text. Keep
// large legacy history bounded in RAM; never read rollout paths or hidden reasoning.
fn history_entries<'a>(
    newest_first: impl Iterator<Item = &'a Value>,
) -> (Vec<CodexHistoryEntry>, bool) {
    const MAX_ENTRIES: usize = 240;
    let mut entries = Vec::new();
    let mut bytes: usize = 0;
    let mut truncated = false;
    'turns: for turn in newest_first {
        let Some(items) = turn["items"].as_array() else {
            continue;
        };
        for item in items.iter().rev() {
            let (role, text) = match item["type"].as_str() {
                Some("agentMessage") => {
                    let role = if item["phase"].as_str() == Some("commentary") {
                        CodexRole::Progress
                    } else {
                        CodexRole::Assistant
                    };
                    (role, item["text"].as_str().unwrap_or_default().to_owned())
                }
                Some("userMessage") => {
                    let raw = item["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|part| match part["type"].as_str() {
                            Some("text") => part["text"].as_str(),
                            Some("image" | "localImage") => Some("[Image attachment]"),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let text = super::agent_instructions::strip_prompt_envelope(&raw);
                    (CodexRole::User, text)
                }
                _ => continue,
            };
            if text.is_empty() {
                continue;
            }
            if entries.len() == MAX_ENTRIES || bytes.saturating_add(text.len()) > MAX_RESPONSE_BYTES
            {
                truncated = true;
                break 'turns;
            }
            bytes += text.len();
            entries.push(CodexHistoryEntry { role, text });
        }
    }
    entries.reverse();
    (entries, truncated)
}

fn write_frame(writer: &mut impl Write, frame: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, frame)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn bound_output_preview(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut lines: Vec<&str> = trimmed.lines().collect();
    let truncated_lines = lines.len() > MAX_TOOL_OUTPUT_LINES;
    if truncated_lines {
        lines.truncate(MAX_TOOL_OUTPUT_LINES);
    }
    let joined = lines.join("\n");
    let mut out = truncate_utf8(&joined, MAX_TOOL_OUTPUT_BYTES).to_owned();
    if truncated_lines || joined.len() > MAX_TOOL_OUTPUT_BYTES {
        out.push_str("\n…");
    }
    Some(out)
}

fn rel_path_display(workspace: &Path, raw: &str) -> String {
    let path = Path::new(raw);
    if let Ok(rel) = path.strip_prefix(workspace) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    raw.replace('\\', "/")
}

fn extract_reasoning_summary(item: &Value) -> Option<String> {
    if let Some(arr) = item["summary"].as_array() {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|entry| {
                entry
                    .as_str()
                    .or_else(|| entry["text"].as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n\n"));
        }
    }
    item["summary"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn parse_token_usage(params: &Value) -> Option<CodexUsage> {
    let usage = if params["tokenUsage"].is_object() {
        &params["tokenUsage"]
    } else if params["usage"].is_object() {
        &params["usage"]
    } else {
        params
    };
    let size = usage["modelContextWindow"]
        .as_u64()
        .or_else(|| usage["contextWindow"].as_u64())
        .or_else(|| usage["size"].as_u64())
        .unwrap_or(0);
    let last = if usage["last"].is_object() {
        &usage["last"]
    } else if usage["total"].is_object() {
        &usage["total"]
    } else {
        usage
    };
    let used = last["totalTokens"]
        .as_u64()
        .or_else(|| last["inputTokens"].as_u64())
        .or_else(|| usage["used"].as_u64())
        .unwrap_or(0);
    (used > 0 || size > 0).then_some(CodexUsage { used, size })
}

fn parse_diff_preview(path: String, diff: &str) -> CodexEditPreview {
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut lines = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix('+')
            && !line.starts_with("+++")
        {
            added += 1;
            if lines.len() < MAX_DIFF_PREVIEW_LINES {
                lines.push(CodexDiffLine::Added(rest.to_owned()));
            }
        } else if let Some(rest) = line.strip_prefix('-')
            && !line.starts_with("---")
        {
            removed += 1;
            if lines.len() < MAX_DIFF_PREVIEW_LINES {
                lines.push(CodexDiffLine::Removed(rest.to_owned()));
            }
        }
    }
    CodexEditPreview {
        path,
        added,
        removed,
        lines,
    }
}

fn parse_tool_info(id: &str, kind: &str, item: &Value, workspace: &Path) -> Option<CodexToolInfo> {
    let tool_kind = match kind {
        "commandExecution" => CodexToolKind::Command,
        "fileChange" => CodexToolKind::FileChange,
        "mcpToolCall" | "dynamicToolCall" => CodexToolKind::Tool,
        "webSearch" => CodexToolKind::WebSearch,
        "collabAgentToolCall" => CodexToolKind::Agent,
        _ => return None,
    };

    match tool_kind {
        CodexToolKind::Command => {
            let cmd = item["command"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    item["command"].as_array().map(|parts| {
                        parts
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                })
                .or_else(|| {
                    item["commandActions"]
                        .as_array()
                        .and_then(|arr| arr.first())
                        .and_then(|a| a["command"].as_str())
                        .map(str::to_owned)
                })
                .or_else(|| item["parsedCmd"].as_str().map(str::to_owned))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Run command".into());
            let output_preview = item["aggregatedOutput"]
                .as_str()
                .or_else(|| item["output"].as_str())
                .or_else(|| item["stdout"].as_str())
                .or_else(|| item["stderr"].as_str())
                .and_then(bound_output_preview);
            Some(CodexToolInfo {
                id: id.into(),
                kind: tool_kind,
                title: cmd,
                file_path: None,
                output_preview,
                edit: None,
            })
        }
        CodexToolKind::FileChange => {
            let mut paths = Vec::new();
            let mut first_diff: Option<(String, String)> = None;
            if let Some(changes) = item["changes"].as_array() {
                for change in changes {
                    if let Some(p) = change["path"]
                        .as_str()
                        .or_else(|| change["filePath"].as_str())
                    {
                        let rel = rel_path_display(workspace, p);
                        if first_diff.is_none()
                            && let Some(diff) =
                                change["diff"].as_str().or_else(|| change["patch"].as_str())
                        {
                            first_diff = Some((rel.clone(), diff.to_owned()));
                        }
                        paths.push(rel);
                    }
                }
            }
            if paths.is_empty()
                && let Some(p) = item["path"].as_str().or_else(|| item["filePath"].as_str())
            {
                let rel = rel_path_display(workspace, p);
                if let Some(diff) = item["diff"].as_str().or_else(|| item["patch"].as_str()) {
                    first_diff = Some((rel.clone(), diff.to_owned()));
                }
                paths.push(rel);
            }
            let file_path = paths.first().cloned();
            let title = match paths.as_slice() {
                [] => "File changes".into(),
                [only] => only.clone(),
                [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
            };
            let edit = first_diff.map(|(path, diff)| parse_diff_preview(path, &diff));
            let output_preview = if edit.is_none() {
                item["output"].as_str().and_then(bound_output_preview)
            } else {
                None
            };
            Some(CodexToolInfo {
                id: id.into(),
                kind: tool_kind,
                title,
                file_path,
                output_preview,
                edit,
            })
        }
        CodexToolKind::Tool => {
            let name = item["tool"]
                .as_str()
                .or_else(|| item["toolName"].as_str())
                .or_else(|| item["name"].as_str())
                .unwrap_or("Use tool");
            let title = if let Some(server) = item["server"].as_str().filter(|s| !s.is_empty()) {
                format!("{server} · {name}")
            } else {
                name.to_owned()
            };
            let output_preview = super::capabilities::tool_preview(
                item.get("arguments"),
                extract_tool_call_output(item).and_then(|s| bound_output_preview(&s)),
            );
            Some(CodexToolInfo {
                id: id.into(),
                kind: tool_kind,
                title,
                file_path: None,
                output_preview,
                edit: None,
            })
        }
        CodexToolKind::WebSearch => {
            let title = item["query"]
                .as_str()
                .or_else(|| item["url"].as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Search web")
                .to_owned();
            Some(CodexToolInfo {
                id: id.into(),
                kind: tool_kind,
                title,
                file_path: None,
                output_preview: None,
                edit: None,
            })
        }
        CodexToolKind::Agent => {
            let tool = item["tool"].as_str().unwrap_or("");
            let receivers = item["receiverThreadIds"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            let title = format_collab_tool_title(item, tool, receivers);
            let output_preview = extract_collab_output_preview(item);
            Some(CodexToolInfo {
                id: id.into(),
                kind: tool_kind,
                title,
                file_path: None,
                output_preview,
                edit: None,
            })
        }
    }
}

fn extract_tool_call_output(item: &Value) -> Option<String> {
    if let Some(_err) = item["error"]
        .as_str()
        .or_else(|| item["error"]["message"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return Some("Tool failed. Check server status and authentication.".into());
    }
    if let Some(s) = item["result"]
        .as_str()
        .or_else(|| item["output"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return Some(s.to_owned());
    }
    if let Some(content) = item["result"]["content"].as_array() {
        let mut parts = Vec::new();
        for entry in content {
            if let Some(text) = entry["text"].as_str().filter(|s| !s.trim().is_empty()) {
                parts.push(text.to_owned());
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    if let Some(items) = item["contentItems"].as_array() {
        let mut parts = Vec::new();
        for entry in items {
            if let Some(text) = entry["text"].as_str().filter(|s| !s.trim().is_empty()) {
                parts.push(text.to_owned());
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    if let Some(structured) = item["result"].get("structuredContent")
        && !structured.is_null()
        && let Ok(pretty) = serde_json::to_string_pretty(structured)
    {
        return Some(pretty);
    }
    None
}

fn format_collab_tool_title(item: &Value, tool: &str, receiver_count: usize) -> String {
    let base = match tool {
        "spawnAgent" => "Spawn subagent",
        "sendInput" | "sendMessage" => "Message subagent",
        "followupTask" => "Follow-up subagent",
        "resumeAgent" => "Resume subagent",
        "wait" => {
            if receiver_count > 1 {
                return format!("Wait for {receiver_count} subagents");
            }
            "Wait for subagent"
        }
        "closeAgent" => "Close subagent",
        "interruptAgent" => "Stop subagent",
        "listAgents" => "List subagents",
        _ => item["agentRole"]
            .as_str()
            .or_else(|| item["role"].as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Coordinate subagent"),
    };
    if let Some(prompt) = item["prompt"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let snippet: String = prompt
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(72)
            .collect();
        if !snippet.is_empty() {
            return format!("{base} · {snippet}");
        }
    }
    if receiver_count > 1 {
        format!("{base} ({receiver_count})")
    } else {
        base.to_owned()
    }
}

fn extract_collab_output_preview(item: &Value) -> Option<String> {
    let mut sections = Vec::new();
    if let Some(states) = item["agentsStates"].as_object() {
        let mut keys: Vec<&String> = states.keys().collect();
        keys.sort();
        let multi = keys.len() > 1;
        for tid in keys {
            let state = &states[tid];
            if let Some(msg) = state["message"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if multi {
                    let status = state["status"].as_str().unwrap_or("");
                    let label = short_agent_label(tid);
                    if status.is_empty() {
                        sections.push(format!("[{label}]\n{msg}"));
                    } else {
                        sections.push(format!("[{label} · {status}]\n{msg}"));
                    }
                } else {
                    sections.push(msg.to_owned());
                }
            }
        }
    }
    if !sections.is_empty() {
        return bound_output_preview(&sections.join("\n\n"));
    }
    item["prompt"].as_str().and_then(bound_output_preview)
}

fn parse_collab_status(raw: &str) -> SubagentStatus {
    match raw {
        "pendingInit" | "running" => SubagentStatus::Active,
        "completed" => SubagentStatus::Completed,
        "errored" | "notFound" => SubagentStatus::Failed,
        "interrupted" | "shutdown" => SubagentStatus::Stopped,
        _ => SubagentStatus::Active,
    }
}

fn short_agent_label(tid: &str) -> String {
    let trimmed = tid.trim();
    if trimmed.len() <= 14 {
        return trimmed.to_owned();
    }
    if let Some(last) = trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty() && s.len() < trimmed.len())
    {
        return last.to_owned();
    }
    format!("agent-{}", &trimmed[..8])
}

fn parse_collab_subagents(item: &Value, completed_call: bool) -> Vec<CodexSubagentUpdate> {
    let tool = item["tool"].as_str().unwrap_or("");
    let (model, reasoning) = parse_subagent_model_and_reasoning(
        item["model"].as_str(),
        item["reasoningEffort"].as_str(),
    );
    let detail = item["prompt"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| {
            let one_line: String = p.split_whitespace().collect::<Vec<_>>().join(" ");
            if one_line.chars().count() > 140 {
                let mut out: String = one_line.chars().take(139).collect();
                out.push('…');
                out
            } else {
                one_line
            }
        });
    let mut updates = Vec::new();
    let mut seen = HashSet::new();

    if let Some(states) = item["agentsStates"].as_object() {
        let mut keys: Vec<&String> = states.keys().collect();
        keys.sort();
        for tid in keys {
            let state = &states[tid];
            let status = state["status"]
                .as_str()
                .map(parse_collab_status)
                .unwrap_or(SubagentStatus::Active);
            let output = state["message"].as_str().and_then(bound_output_preview);
            seen.insert(tid.clone());
            updates.push(CodexSubagentUpdate {
                id: tid.clone(),
                role: Some(short_agent_label(tid)),
                model: model.clone(),
                reasoning: reasoning.clone(),
                detail: detail.clone(),
                status,
                output,
            });
        }
    }

    if let Some(receivers) = item["receiverThreadIds"].as_array() {
        let fallback_status = match tool {
            "closeAgent" | "interruptAgent" if completed_call => SubagentStatus::Stopped,
            _ if completed_call && item["status"].as_str() == Some("failed") => {
                SubagentStatus::Failed
            }
            _ => SubagentStatus::Active,
        };
        for tid in receivers.iter().filter_map(Value::as_str) {
            if !tid.is_empty() && seen.insert(tid.to_owned()) {
                updates.push(CodexSubagentUpdate {
                    id: tid.to_owned(),
                    role: Some(short_agent_label(tid)),
                    model: model.clone(),
                    reasoning: reasoning.clone(),
                    detail: detail.clone(),
                    status: fallback_status,
                    output: None,
                });
            }
        }
    }

    updates
}

fn parse_subagent_activity(item: &Value) -> Option<CodexSubagentUpdate> {
    let tid = item["agentThreadId"].as_str()?.trim();
    if tid.is_empty() {
        return None;
    }
    let path = item["agentPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let role = path.map(|p| {
        p.rsplit('/')
            .next()
            .filter(|seg| !seg.is_empty())
            .unwrap_or(p)
            .to_owned()
    });
    let status = match item["kind"].as_str() {
        Some("completed") => SubagentStatus::Completed,
        Some("interrupted") => SubagentStatus::Stopped,
        _ => SubagentStatus::Active,
    };
    let (model, reasoning) = parse_subagent_model_and_reasoning(
        item["model"].as_str(),
        item["reasoningEffort"].as_str(),
    );
    Some(CodexSubagentUpdate {
        id: tid.to_owned(),
        role,
        model,
        reasoning,
        detail: None,
        status,
        output: None,
    })
}

fn parse_plan_update(params: &Value) -> (Option<String>, Vec<PlanEntry>) {
    let explanation = params["explanation"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let steps = params["plan"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| {
                    let content = entry["step"]
                        .as_str()
                        .or_else(|| entry["content"].as_str())?
                        .trim()
                        .to_owned();
                    if content.is_empty() {
                        return None;
                    }
                    let status = match entry["status"].as_str() {
                        Some("completed" | "done") => PlanStatus::Completed,
                        Some("inProgress" | "in_progress" | "running") => PlanStatus::InProgress,
                        Some("failed" | "error") => PlanStatus::Failed,
                        Some("skipped") => PlanStatus::Skipped,
                        _ => PlanStatus::Pending,
                    };
                    Some(PlanEntry { content, status })
                })
                .collect()
        })
        .unwrap_or_default();
    (explanation, steps)
}

fn parse_quick_questions(item: &Value) -> Vec<CodexQuickQuestion> {
    item["questions"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|q| {
                    let header = q["header"].as_str().map(str::trim).unwrap_or("").to_owned();
                    let title = q["question"]
                        .as_str()
                        .or_else(|| q["title"].as_str())
                        .or_else(|| q["prompt"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(header.as_str())
                        .to_owned();
                    if title.is_empty() {
                        return None;
                    }
                    let options = q["options"]
                        .as_array()
                        .map(|opts| {
                            opts.iter()
                                .filter_map(|opt| {
                                    if let Some(s) =
                                        opt.as_str().map(str::trim).filter(|s| !s.is_empty())
                                    {
                                        return Some(SelectOption {
                                            value: s.to_owned(),
                                            label: s.to_owned(),
                                            description: None,
                                        });
                                    }
                                    let label = opt["label"]
                                        .as_str()
                                        .or_else(|| opt["title"].as_str())?
                                        .trim();
                                    if label.is_empty() {
                                        return None;
                                    }
                                    let description = opt["description"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned);
                                    Some(SelectOption {
                                        value: label.to_owned(),
                                        label: label.to_owned(),
                                        description,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(CodexQuickQuestion {
                        header,
                        title,
                        options,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_approval_request(
    request_id: Value,
    method: &str,
    params: &Value,
    workspace: &Path,
) -> Option<(CodexApprovalRequest, PendingServerKind)> {
    let reason = params["reason"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    match method {
        "item/commandExecution/requestApproval" => {
            let item_id = params["itemId"].as_str().unwrap_or("").to_owned();
            let command = params["command"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    params["commandActions"]
                        .as_array()
                        .and_then(|a| a.first())
                        .and_then(|act| act["command"].as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "Run command".into());
            let cwd = params["cwd"]
                .as_str()
                .map(|c| rel_path_display(workspace, c));
            let network_host = params["networkApprovalContext"]["host"]
                .as_str()
                .map(|host| {
                    if let Some(proto) = params["networkApprovalContext"]["protocol"].as_str() {
                        format!("{proto}://{host}")
                    } else {
                        host.to_owned()
                    }
                });
            let human_only = params["kind"].as_str() == Some("humanCommand");
            let proposed_execpolicy = params["proposedExecpolicyAmendment"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty() && !human_only);
            let proposed_network_policy = params["proposedNetworkPolicyAmendments"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|entry| {
                            let action = entry["action"].as_str()?.to_owned();
                            let host = entry["host"].as_str()?.to_owned();
                            Some((action, host))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let title = if params["kind"].as_str() == Some("writeStdin") {
                "Approve terminal input".into()
            } else if network_host.is_some() {
                "Approve network access".into()
            } else {
                "Approve command".into()
            };
            Some((
                CodexApprovalRequest {
                    request_id,
                    item_id,
                    title,
                    reason,
                    kind: CodexApprovalKind::Command {
                        command,
                        cwd,
                        network_host,
                        human_only,
                        proposed_execpolicy,
                        proposed_network_policy,
                    },
                },
                PendingServerKind::CommandApproval { human_only },
            ))
        }
        "item/fileChange/requestApproval" => {
            let item_id = params["itemId"].as_str().unwrap_or("").to_owned();
            let grant_root = params["grantRoot"]
                .as_str()
                .map(|p| rel_path_display(workspace, p));
            Some((
                CodexApprovalRequest {
                    request_id,
                    item_id,
                    title: "Approve file changes".into(),
                    reason,
                    kind: CodexApprovalKind::FileChange { grant_root },
                },
                PendingServerKind::FileChangeApproval,
            ))
        }
        "item/permissions/requestApproval" => {
            let item_id = params["itemId"].as_str().unwrap_or("").to_owned();
            let cwd = params["cwd"]
                .as_str()
                .map(|p| rel_path_display(workspace, p))
                .unwrap_or_default();
            let requested = params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let summary = summarize_permission_profile(&requested, workspace);
            Some((
                CodexApprovalRequest {
                    request_id,
                    item_id,
                    title: "Approve additional permissions".into(),
                    reason,
                    kind: CodexApprovalKind::Permissions {
                        cwd,
                        summary,
                        requested,
                    },
                },
                PendingServerKind::PermissionsApproval,
            ))
        }
        "execCommandApproval" => {
            let item_id = params["callId"].as_str().unwrap_or("").to_owned();
            let command = params["command"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Run command".into());
            let cwd = params["cwd"]
                .as_str()
                .map(|p| rel_path_display(workspace, p))
                .unwrap_or_default();
            Some((
                CodexApprovalRequest {
                    request_id,
                    item_id,
                    title: "Approve command".into(),
                    reason,
                    kind: CodexApprovalKind::LegacyCommand { command, cwd },
                },
                PendingServerKind::LegacyApproval,
            ))
        }
        "applyPatchApproval" => {
            let item_id = params["callId"].as_str().unwrap_or("").to_owned();
            let files = params["fileChanges"]
                .as_object()
                .map(|map| {
                    map.keys()
                        .map(|p| rel_path_display(workspace, p))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let grant_root = params["grantRoot"]
                .as_str()
                .map(|p| rel_path_display(workspace, p));
            Some((
                CodexApprovalRequest {
                    request_id,
                    item_id,
                    title: "Approve patch".into(),
                    reason,
                    kind: CodexApprovalKind::LegacyPatch { files, grant_root },
                },
                PendingServerKind::LegacyApproval,
            ))
        }
        _ => None,
    }
}

fn summarize_permission_profile(profile: &Value, workspace: &Path) -> String {
    let mut parts = Vec::new();
    if profile["network"]["enabled"].as_bool() == Some(true) {
        parts.push("Network access".to_owned());
    }
    if let Some(fs) = profile.get("fileSystem").filter(|v| v.is_object()) {
        if let Some(entries) = fs["entries"].as_array() {
            for entry in entries {
                let access = entry["access"].as_str().unwrap_or("access");
                let path = entry["path"]["path"]
                    .as_str()
                    .or_else(|| entry["path"]["pattern"].as_str())
                    .or_else(|| entry["path"]["value"]["kind"].as_str())
                    .map(|p| rel_path_display(workspace, p))
                    .unwrap_or_else(|| "path".into());
                parts.push(format!("{access}: {path}"));
            }
        }
        if let Some(reads) = fs["read"].as_array() {
            for p in reads.iter().filter_map(Value::as_str) {
                parts.push(format!("read: {}", rel_path_display(workspace, p)));
            }
        }
        if let Some(writes) = fs["write"].as_array() {
            for p in writes.iter().filter_map(Value::as_str) {
                parts.push(format!("write: {}", rel_path_display(workspace, p)));
            }
        }
    }
    if parts.is_empty() {
        "Requested additional runtime permissions".into()
    } else {
        parts.join("\n")
    }
}

fn approval_response_json(
    id: &Value,
    kind: &PendingServerKind,
    decision: CodexApprovalDecision,
) -> Value {
    match kind {
        PendingServerKind::CommandApproval { human_only } => {
            let wire = match decision {
                CodexApprovalDecision::Accept => json!("accept"),
                CodexApprovalDecision::AcceptForSession => {
                    if *human_only {
                        json!("accept")
                    } else {
                        json!("acceptForSession")
                    }
                }
                CodexApprovalDecision::AcceptWithExecpolicy(amendment) if !*human_only => {
                    json!({ "acceptWithExecpolicyAmendment": { "execpolicy_amendment": amendment } })
                }
                CodexApprovalDecision::ApplyNetworkPolicy { action, host } if !*human_only => {
                    json!({ "applyNetworkPolicyAmendment": { "network_policy_amendment": { "action": action, "host": host } } })
                }
                CodexApprovalDecision::Cancel => json!("cancel"),
                _ => json!("decline"),
            };
            json!({"id": id, "result": {"decision": wire}})
        }
        PendingServerKind::FileChangeApproval => {
            let wire = match decision {
                CodexApprovalDecision::Accept => "accept",
                CodexApprovalDecision::AcceptForSession => "acceptForSession",
                CodexApprovalDecision::Cancel => "cancel",
                _ => "decline",
            };
            json!({"id": id, "result": {"decision": wire}})
        }
        PendingServerKind::PermissionsApproval => match decision {
            CodexApprovalDecision::GrantPermissions {
                permissions,
                session_scope,
            } => json!({
                "id": id,
                "result": {
                    "permissions": permissions,
                    "scope": if session_scope { "session" } else { "turn" }
                }
            }),
            _ => json!({"id": id, "result": {"permissions": {}, "scope": "turn"}}),
        },
        PendingServerKind::LegacyApproval => {
            let wire = match decision {
                CodexApprovalDecision::Accept => json!("approved"),
                CodexApprovalDecision::AcceptForSession => json!("approved_for_session"),
                CodexApprovalDecision::Cancel => json!("abort"),
                _ => json!({"denied": {"rejection": "User declined"}}),
            };
            json!({"id": id, "result": {"decision": wire}})
        }
        PendingServerKind::UserInput => json!({"id": id, "result": {"answers": {}}}),
        PendingServerKind::Elicitation => ElicitationResponse::Decline.to_codex_json(id),
    }
}

fn deny_request(id: &Value, method: &str) -> Value {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"id":id, "result":{"decision":"decline"}})
        }
        "item/permissions/requestApproval" => {
            json!({"id":id, "result":{"permissions":{}, "scope":"turn"}})
        }
        "execCommandApproval" | "applyPatchApproval" => {
            json!({"id":id, "result":{"decision":{"denied":{"rejection":"Declined"}}}})
        }
        "mcpServer/elicitation/request" => {
            json!({"id":id, "result":{"action":"decline", "content":null}})
        }
        "item/tool/requestUserInput" => json!({"id":id, "result":{"answers":{}}}),
        _ => {
            json!({"id":id, "error":{"code":-32601,"message":"Request not supported by ZEOD"}})
        }
    }
}

fn failure_message(error: &Value) -> String {
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if [
        "401",
        "unauthorized",
        "authentication",
        "not logged in",
        "log in",
        "sign in",
    ]
    .iter()
    .any(|marker| message.contains(marker))
    {
        "Codex needs sign-in. Run `codex login` in a terminal, then reconnect.".into()
    } else if ["rate limit", "usage limit", "quota", "429"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        "Codex reached a usage limit. Check your account or try again later.".into()
    } else if ["invalid params", "method not found", "unsupported"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        "This Codex CLI version rejected the request. Update Codex, then reconnect.".into()
    } else if [
        "fs sandbox",
        "bubblewrap",
        "app-server socket",
        "sandbox helper",
    ]
    .iter()
    .any(|marker| message.contains(marker))
    {
        "Codex could not set up its local sandbox. Check `codex app-server` in a terminal and retry.".into()
    } else if ["timeout", "network", "connection", "failed to connect"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        "Codex couldn't reach its service. Check your connection and try again.".into()
    } else {
        "Codex couldn't complete the request. Check `codex login status` and try again.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(events: &Sender<CodexEvent>) -> Session<'_, Vec<u8>> {
        let mut session = Session::new(Vec::new(), events, PathBuf::from("example"));
        session
            .request("initialize", json!({}), Request::Initialize)
            .unwrap();
        session.receive(&json!({"id":1,"result":{}})).unwrap();
        session
    }

    fn frames(session: &Session<'_, Vec<u8>>) -> Vec<Value> {
        session
            .writer
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect()
    }

    fn begin(session: &mut Session<'_, Vec<u8>>) {
        session.prompt("Inspect the editor".into()).unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"t"}}}))
            .unwrap();
        session
            .receive(&json!({"id":3,"result":{"turn":{"id":"u"}}}))
            .unwrap();
    }

    fn note(method: &str, params: Value) -> Value {
        json!({"method":method,"params":params})
    }

    #[test]
    fn pane_tools_and_mentions_reach_the_provider_without_changing_access() {
        let (tx, _rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.servers.push(
            super::super::capabilities::Server::parse("docs", "https://example.org/mcp").unwrap(),
        );
        session
            .references
            .push(json!({"type":"skill","name":"example","path":"example/SKILL.md"}));
        begin(&mut session);
        let frames = frames(&session);
        assert_eq!(
            frames[2]["params"]["config"]["mcp_servers"]["docs"]["url"],
            "https://example.org/mcp"
        );
        assert_eq!(frames[2]["params"]["sandbox"], "read-only");
        assert_eq!(frames[3]["params"]["input"][1]["type"], "skill");
        assert!(session.references.is_empty());
    }
    #[test]
    fn codex_streams_and_keeps_followups_in_the_same_read_only_thread() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        begin(&mut session);
        let f = frames(&session);
        assert_eq!(f[1]["method"], "initialized");
        assert_eq!(f[2]["params"]["sandbox"], "read-only");
        assert_eq!(f[2]["params"]["approvalPolicy"], "on-request");
        assert_eq!(f[2]["params"]["ephemeral"], false);
        assert_eq!(f[3]["params"]["threadId"], "t");
        assert_eq!(f[3]["params"]["input"][0]["text"], "Inspect the editor");
        for (thread, text) in [("wrong-thread", "ignore"), ("t", "Hello "), ("t", "there")] {
            session
                .receive(&note(
                    "item/agentMessage/delta",
                    json!({"threadId":thread,"turnId":"u","itemId":"a","delta":text}),
                ))
                .unwrap();
        }
        session.receive(&note("item/completed", json!({"threadId":"t","turnId":"u","item":{"type":"agentMessage","id":"a","text":"Hello there"}}))).unwrap();
        session.receive(&note("item/completed", json!({"threadId":"t","turnId":"u","item":{"type":"agentMessage","id":"b","text":"Second section"}}))).unwrap();
        session
            .receive(&note(
                "turn/completed",
                json!({"threadId":"t","turn":{"id":"u","status":"completed"}}),
            ))
            .unwrap();
        assert_eq!(rx.try_recv(), Ok(CodexEvent::Ready));
        assert_eq!(rx.try_recv(), Ok(CodexEvent::ThreadOpened("t".into())));
        assert_eq!(rx.try_recv(), Ok(CodexEvent::MessageDelta("Hello ".into())));
        assert_eq!(rx.try_recv(), Ok(CodexEvent::MessageDelta("there".into())));
        assert_eq!(
            rx.try_recv(),
            Ok(CodexEvent::MessageComplete(
                "Hello there\n\nSecond section".into()
            ))
        );
        assert_eq!(
            rx.try_recv(),
            Ok(CodexEvent::MessageComplete(
                "Hello there\n\nSecond section".into()
            ))
        );
        assert_eq!(
            rx.try_recv(),
            Ok(CodexEvent::TurnFinished(CodexTurnStatus::Completed))
        );
        session.prompt("What tests?".into()).unwrap();
        let f = frames(&session);
        assert_eq!(f[4]["method"], "turn/start");
        assert_eq!(f[4]["params"]["threadId"], "t");
    }

    #[test]
    fn codex_interrupt_is_sent_with_turn_id_even_when_stop_arrives_first() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.prompt("Any long task".into()).unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"t"}}}))
            .unwrap();
        session.interrupt().unwrap();
        assert_eq!(frames(&session).len(), 4);
        // Notifications may precede the turn/start response.
        session
            .receive(&note(
                "turn/started",
                json!({"threadId":"t","turn":{"id":"u"}}),
            ))
            .unwrap();
        let f = frames(&session);
        assert_eq!(f[4]["method"], "turn/interrupt");
        assert_eq!(f[4]["params"], json!({"turnId":"u","threadId":"t"}));
        session
            .receive(&note(
                "turn/completed",
                json!({"threadId":"t","turn":{"id":"u","status":"interrupted"}}),
            ))
            .unwrap();
        session
            .receive(&json!({"id":3,"result":{"turn":{"id":"u"}}}))
            .unwrap();
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok()).last(),
            Some(CodexEvent::TurnFinished(CodexTurnStatus::Cancelled))
        );
        assert!(session.turn.is_none());
        assert!(session.deadline().is_none());
    }

    #[test]
    fn codex_does_not_send_cancelled_prompt_or_bind_new_prompt_to_old_thread() {
        let (tx, _rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.prompt("old".into()).unwrap();
        session.interrupt().unwrap();
        session.prompt("new".into()).unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"old"}}}))
            .unwrap();
        session
            .receive(&json!({"id":3,"result":{"thread":{"id":"new"}}}))
            .unwrap();
        let f = frames(&session);
        assert_eq!(f[4]["method"], "thread/unsubscribe");
        assert_eq!(f[4]["params"]["threadId"], "old");
        assert_eq!(f[5]["params"]["threadId"], "new");
        assert_eq!(f[5]["params"]["input"][0]["text"], "new");
    }

    #[test]
    fn codex_surfaces_interactive_approvals_declines_when_never_and_redacts_errors() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        begin(&mut session);
        session
            .receive(&json!({
                "id":"server-id",
                "method":"item/commandExecution/requestApproval",
                "params":{"threadId":"t","turnId":"u","itemId":"cmd-1","command":"cargo test","cwd":"example","startedAtMs":1}
            }))
            .unwrap();
        session
            .receive(&json!({
                "id":"permission-id",
                "method":"item/permissions/requestApproval",
                "params":{"threadId":"t","turnId":"u","itemId":"perm-1","cwd":"example","permissions":{"network":{"enabled":true}},"startedAtMs":1}
            }))
            .unwrap();
        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ApprovalRequested(req) if req.request_id == json!("server-id")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ApprovalRequested(req) if req.request_id == json!("permission-id")
        )));
        session
            .respond_approval(&json!("server-id"), CodexApprovalDecision::AcceptForSession)
            .unwrap();
        session
            .respond_approval(
                &json!("permission-id"),
                CodexApprovalDecision::GrantPermissions {
                    permissions: json!({"network":{"enabled":true}}),
                    session_scope: false,
                },
            )
            .unwrap();
        let f = frames(&session);
        assert_eq!(
            f[4],
            json!({"id":"server-id","result":{"decision":"acceptForSession"}})
        );
        assert_eq!(f[5]["result"]["permissions"]["network"]["enabled"], true);
        assert_eq!(f[5]["result"]["scope"], "turn");
        session.receive(&note("turn/completed", json!({"threadId":"t","turn":{"id":"u","status":"failed","error":{"message":"401 unauthorized SECRET"}}}))).unwrap();
        match std::iter::from_fn(|| rx.try_recv().ok()).last() {
            Some(CodexEvent::TurnFinished(CodexTurnStatus::Failed(message))) => {
                assert!(message.contains("codex login"));
                assert!(!message.contains("SECRET"));
            }
            event => panic!("expected a sanitized turn error, got {event:?}"),
        }

        // Explicit Never policy still auto-declines approval requests immediately.
        session
            .prompt_with_options(
                "Never prompt".into(),
                Vec::new(),
                CodexAccess::ReadOnly,
                CodexApprovalPolicy::Never,
                CodexSelection::default(),
            )
            .unwrap();
        session
            .receive(&json!({"id":4,"result":{"turn":{"id":"u2"}}}))
            .unwrap();
        session
            .receive(&json!({
                "id":"auto-deny",
                "method":"item/commandExecution/requestApproval",
                "params":{"threadId":"t","turnId":"u2","itemId":"cmd-2","command":"rm -rf","startedAtMs":1}
            }))
            .unwrap();
        assert_eq!(
            frames(&session).last().unwrap(),
            &json!({"id":"auto-deny","result":{"decision":"decline"}})
        );
    }

    #[test]
    fn auto_review_preserves_access_and_can_be_disabled_on_followup() {
        let (tx, _rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session
            .prompt_with_options(
                "Inspect".into(),
                Vec::new(),
                CodexAccess::ReadOnly,
                CodexApprovalPolicy::Auto,
                CodexSelection::default(),
            )
            .unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"t"}}}))
            .unwrap();
        let f = frames(&session);
        for frame in &f[2..=3] {
            assert_eq!(frame["params"]["approvalsReviewer"], "auto_review");
            assert_eq!(frame["params"]["approvalPolicy"], "on-request");
        }
        assert_eq!(f[2]["params"]["sandbox"], "read-only");
        assert_eq!(f[3]["params"]["sandboxPolicy"]["type"], "readOnly");
        session
            .receive(&json!({"id":3,"result":{"turn":{"id":"u"}}}))
            .unwrap();
        session
            .receive(&note(
                "turn/completed",
                json!({"threadId":"t","turn":{"id":"u","status":"completed"}}),
            ))
            .unwrap();
        session.prompt("Continue".into()).unwrap();
        assert_eq!(frames(&session)[4]["params"]["approvalsReviewer"], "user");
    }

    #[test]
    fn codex_workspace_mode_is_opt_in_and_bounded_for_each_turn() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session
            .prompt_with_access("Make a local edit".into(), CodexAccess::WorkspaceWrite)
            .unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"t"}}}))
            .unwrap();
        session
            .receive(&json!({"id":3,"result":{"turn":{"id":"u"}}}))
            .unwrap();
        session
            .receive(&note(
                "turn/completed",
                json!({"threadId":"t","turn":{"id":"u","status":"completed"}}),
            ))
            .unwrap();
        let f = frames(&session);
        assert_eq!(f[2]["params"]["sandbox"], "workspace-write");
        assert_eq!(
            f[2]["params"]["config"]["sandbox_workspace_write"]["network_access"],
            false
        );
        assert_eq!(f[3]["params"]["approvalPolicy"], "on-request");
        assert_eq!(
            f[3]["params"]["sandboxPolicy"],
            json!({
                "type":"workspaceWrite", "writableRoots":["example"], "networkAccess":false,
                "excludeTmpdirEnvVar":true, "excludeSlashTmp":true,
            })
        );
        session.prompt("No silent access changes".into()).unwrap();
        assert_eq!(frames(&session).len(), 4);
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok()).last(),
            Some(CodexEvent::TurnFinished(CodexTurnStatus::Failed(
                "Start a new chat to change Codex access.".into()
            )))
        );
        session.new_thread().unwrap();
        session.prompt("Read-only after reset".into()).unwrap();
        assert_eq!(frames(&session)[5]["params"]["sandbox"], "read-only");
    }

    #[test]
    fn codex_demo_mode_cannot_send_to_real_cli() {
        let (tx, rx) = async_channel::unbounded();
        for (demo, agent, accepts) in [
            (true, "ordinary Codex", false),
            (false, DEMO_USER_AGENT, false),
            (true, DEMO_USER_AGENT, true),
        ] {
            let mut session = Session::new(Vec::new(), &tx, PathBuf::from("example"));
            session.demo = demo;
            session
                .request("initialize", json!({}), Request::Initialize)
                .unwrap();
            let result = session.receive(&json!({"id":1,"result":{"userAgent":agent}}));
            assert_eq!(result.is_ok(), accepts);
            assert_eq!(rx.try_recv().ok(), accepts.then_some(CodexEvent::Ready));
            if !accepts {
                assert_eq!(frames(&session).len(), 1);
            }
        }
    }

    #[test]
    fn codex_catalog_supplies_model_and_effort_to_the_actual_wire_requests() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.list_models().unwrap();
        session.receive(&json!({"id":2,"result":{"data":[
            {"model":"selected-model","id":"catalog-id","displayName":"Selected","isDefault":true,
             "defaultReasoningEffort":"medium","supportedReasoningEfforts":[{"reasoningEffort":"medium"},{"reasoningEffort":"ultra"}]},
            {"model":"hidden","hidden":true}
        ]}})).unwrap();
        assert_eq!(session.models.len(), 1);
        assert_eq!(session.models[0].efforts[1].id, "ultra");
        let choice = CodexSelection {
            model: Some("selected-model".into()),
            effort: Some("ultra".into()),
        };
        session
            .prompt_with_selection(
                "Change layout?".into(),
                Vec::new(),
                CodexAccess::ReadOnly,
                choice,
            )
            .unwrap();
        session
            .receive(&json!({"id":3,"result":{"thread":{"id":"t"}}}))
            .unwrap();
        let f = frames(&session);
        assert_eq!(f[3]["params"]["model"], "selected-model");
        assert_eq!(f[4]["params"]["model"], "selected-model");
        assert_eq!(f[4]["params"]["effort"], "ultra");
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .any(|event| matches!(event,CodexEvent::ModelsListed(models) if models.len()==1))
        );
    }

    #[test]
    fn codex_history_filters_project_and_hydrates_only_selected_chat() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.list_threads().unwrap();
        session
            .receive(&json!({"id":2,"result":{"data":[
                {"id":"mine","cwd":"example","name":"Saved discussion","updatedAt":42},
                {"id":"foreign","cwd":"elsewhere","name":"Not visible"},
                {"id":"child","cwd":"example","parentThreadId":"mine"}
            ]}}))
            .unwrap();
        assert_eq!(rx.try_recv().unwrap(), CodexEvent::Ready);
        assert_eq!(
            rx.try_recv().unwrap(),
            CodexEvent::ThreadsListed(vec![CodexThread {
                id: "mine".into(),
                title: "Saved discussion".into(),
                updated_at: 42
            }])
        );
        session
            .open_thread("foreign".into(), CodexAccess::ReadOnly)
            .unwrap();
        assert!(matches!(rx.try_recv(), Ok(CodexEvent::HistoryFailed(_))));
        assert_eq!(frames(&session).len(), 3);
        session
            .open_thread("mine".into(), CodexAccess::ReadOnly)
            .unwrap();
        session.receive(&json!({"id":3,"result":{"thread":{"id":"mine","cwd":"example","historyMode":"paginated","status":{"type":"notLoaded"},"model":"base","reasoningEffort":"high"}}})).unwrap();
        let f = frames(&session);
        assert_eq!(f[3]["params"]["includeTurns"], false);
        assert_eq!(f[4]["method"], "thread/turns/list");
        session.receive(&json!({"id":4,"result":{"data":[
            {"items":[{"type":"userMessage","content":[{"type":"text","text":"Second"}]},{"type":"reasoning","text":"must not show"},{"type":"agentMessage","text":"Second reply"}]},
            {"items":[{"type":"userMessage","content":[{"type":"text","text":"First"}]},{"type":"agentMessage","text":"First reply"}]}
        ],"nextCursor":"older"}})).unwrap();
        let CodexEvent::HistoryLoaded {
            entries,
            truncated,
            selection,
        } = rx.try_recv().unwrap()
        else {
            panic!("history not hydrated")
        };
        assert_eq!(
            entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
            vec!["First", "First reply", "Second", "Second reply"]
        );
        assert!(truncated);
        assert_eq!(selection.model.as_deref(), Some("base"));
        assert!(session.thread_needs_resume);
        session.prompt("Follow-up".into()).unwrap();
        assert_eq!(frames(&session)[5]["method"], "thread/read");
        session.receive(&json!({"id":5,"result":{"thread":{"id":"mine","cwd":"example","status":{"type":"notLoaded"}}}})).unwrap();
        let f = frames(&session);
        assert_eq!(f[6]["method"], "thread/resume");
        assert_eq!(f[6]["params"]["approvalsReviewer"], "user");
        assert_eq!(f[6]["params"]["sandbox"], "read-only");
        session.receive(&json!({"id":6,"result":{"thread":{"id":"mine","cwd":"example","status":{"type":"idle"}}}})).unwrap();
        assert_eq!(frames(&session)[7]["method"], "turn/start");
        assert_eq!(frames(&session)[7]["params"]["threadId"], "mine");
    }

    #[test]
    fn codex_refuses_resume_if_metadata_changes_or_thread_is_active() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.listed_threads.insert("mine".into());
        session
            .open_thread("mine".into(), CodexAccess::ReadOnly)
            .unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"mine","cwd":"elsewhere"}}}))
            .unwrap();
        assert!(session.opening.is_none());
        assert_eq!(frames(&session).len(), 3);
        session.thread = Some("mine".into());
        session.thread_needs_resume = true;
        session.prompt("Try active".into()).unwrap();
        session.receive(&json!({"id":3,"result":{"thread":{"id":"mine","cwd":"example","status":{"type":"active"}}}})).unwrap();
        assert_eq!(frames(&session).len(), 4);
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|event| matches!(
                    event,
                    CodexEvent::HistoryFailed(_)
                        | CodexEvent::TurnFinished(CodexTurnStatus::Failed(_))
                ))
                .count(),
            2
        );
        assert!(session.thread_needs_resume);
    }

    #[test]
    fn codex_legacy_history_remains_open_when_resume_preflight_fails() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        session.listed_threads.insert("legacy".into());
        session
            .open_thread("legacy".into(), CodexAccess::ReadOnly)
            .unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"legacy","cwd":"example"}}}))
            .unwrap();
        assert_eq!(frames(&session)[3]["params"]["includeTurns"], true);
        session.receive(&json!({"id":3,"result":{"thread":{"id":"legacy","cwd":"example","turns":[{"items":[{"type":"agentMessage","text":"Preserved reply"}]}]}}})).unwrap();
        assert!(std::iter::from_fn(||rx.try_recv().ok()).any(|event| matches!(event,CodexEvent::HistoryLoaded {entries,..} if entries[0].text=="Preserved reply")));
        session.prompt("Follow-up".into()).unwrap();
        session
            .receive(&json!({"id":4,"result":{"thread":{"id":"legacy","cwd":"example"}}}))
            .unwrap();
        session
            .receive(&json!({"id":5,"error":{"code":-32603,"message":"fs sandbox helper failed"}}))
            .unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(CodexEvent::TurnFinished(CodexTurnStatus::Failed(_)))
        ));
        assert!(session.thread_needs_resume);
        assert_eq!(session.thread.as_deref(), Some("legacy"));
        assert!(
            !frames(&session)
                .iter()
                .any(|value| value["method"] == "turn/start")
        );
    }

    #[test]
    fn codex_rejects_non_json_without_hanging() {
        let (wire, rx) = mpsc::sync_channel(8);
        read_frames(b"\n{\"id\":1}\ninvalid\n".as_slice(), &wire);
        assert!(matches!(rx.try_recv(), Ok(Input::Frame(value)) if value["id"] == 1));
        assert!(matches!(rx.try_recv(), Ok(Input::ProtocolError)));
    }

    #[test]
    fn codex_streams_reasoning_rich_tools_diffs_usage_and_image_inputs() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        let img = CodexImageInput {
            path: None,
            mime_type: "image/png".into(),
            base64_data: "AAAA".into(),
        };
        session
            .prompt_with_selection(
                "Inspect screenshot".into(),
                vec![img],
                CodexAccess::ReadOnly,
                CodexSelection::default(),
            )
            .unwrap();
        session
            .receive(&json!({"id":2,"result":{"thread":{"id":"t"}}}))
            .unwrap();
        session
            .receive(&json!({"id":3,"result":{"turn":{"id":"u"}}}))
            .unwrap();
        let f = frames(&session);
        assert_eq!(f[3]["params"]["input"][0]["type"], "text");
        assert_eq!(f[3]["params"]["input"][1]["type"], "image");
        assert_eq!(
            f[3]["params"]["input"][1]["url"],
            "data:image/png;base64,AAAA"
        );

        session
            .receive(&note(
                "thread/tokenUsage/updated",
                json!({"threadId":"t","tokenUsage":{"modelContextWindow":200000,"last":{"totalTokens":12400}}}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/reasoning/summaryTextDelta",
                json!({"threadId":"t","turnId":"u","delta":"Checking layout..."}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/started",
                json!({"threadId":"t","turnId":"u","item":{"id":"cmd-1","type":"commandExecution","command":"cargo test"}}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/commandExecution/outputDelta",
                json!({"threadId":"t","turnId":"u","itemId":"cmd-1","delta":"running 1 test\n"}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/completed",
                json!({"threadId":"t","turnId":"u","item":{"id":"edit-1","type":"fileChange","status":"completed","changes":[{"path":"example/src/app.rs","diff":"--- a/src/app.rs\n+++ b/src/app.rs\n-old\n+new\n+more"}]}}),
            ))
            .unwrap();

        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(events.contains(&CodexEvent::UsageUpdated(CodexUsage {
            used: 12400,
            size: 200000
        })));
        assert!(events.contains(&CodexEvent::ReasoningDelta("Checking layout...".into())));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ToolStarted(info)
                if info.id == "cmd-1" && info.kind == CodexToolKind::Command && info.title == "cargo test"
        )));
        assert!(events.contains(&CodexEvent::ToolOutputDelta {
            id: "cmd-1".into(),
            delta: "running 1 test\n".into()
        }));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ToolFinished { info, failed: false }
                if info.id == "edit-1"
                    && info.file_path.as_deref() == Some("src/app.rs")
                    && info.edit.as_ref().is_some_and(|ed| ed.added == 2 && ed.removed == 1)
        )));
    }

    #[test]
    fn codex_handles_subagents_plans_user_input_elicitations_and_progress_phases() {
        let (tx, rx) = async_channel::unbounded();
        let mut session = ready(&tx);
        begin(&mut session);
        while rx.try_recv().is_ok() {}

        // 1. Live todo plan updates.
        session
            .receive(&note(
                "turn/plan/updated",
                json!({
                    "threadId": "t",
                    "turnId": "u",
                    "explanation": "Auditing Codex pane",
                    "plan": [
                        { "step": "Inspect service", "status": "completed" },
                        { "step": "Wire UI", "status": "inProgress" }
                    ]
                }),
            ))
            .unwrap();

        // 2. Subagent activity + preserved subagent output.
        session
            .receive(&note(
                "item/completed",
                json!({
                    "threadId": "t",
                    "turnId": "u",
                    "item": {
                        "id": "sub-act-1",
                        "type": "subAgentActivity",
                        "agentPath": "root/auditor",
                        "agentThreadId": "sub-thread-1",
                        "kind": "started",
                        "model": "gpt-5.4",
                        "reasoningEffort": "high"
                    }
                }),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/completed",
                json!({
                    "threadId": "t",
                    "turnId": "u",
                    "item": {
                        "id": "collab-1",
                        "type": "collabAgentToolCall",
                        "tool": "wait",
                        "senderThreadId": "t",
                        "receiverThreadIds": ["sub-thread-1"],
                        "status": "completed",
                        "agentsStates": {
                            "sub-thread-1": {
                                "status": "completed",
                                "message": "Found 3 missing handlers in codex.rs"
                            }
                        }
                    }
                }),
            ))
            .unwrap();

        // 3. Progress commentary kept separate from final answer.
        session
            .receive(&note(
                "item/started",
                json!({"threadId":"t","turnId":"u","item":{"id":"m1","type":"agentMessage","text":"","phase":"commentary"}}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/agentMessage/delta",
                json!({"threadId":"t","turnId":"u","itemId":"m1","delta":"Checking tests..."}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/completed",
                json!({"threadId":"t","turnId":"u","item":{"id":"m1","type":"agentMessage","text":"Checking tests...","phase":"commentary"}}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/started",
                json!({"threadId":"t","turnId":"u","item":{"id":"m2","type":"agentMessage","text":"","phase":"final_answer"}}),
            ))
            .unwrap();
        session
            .receive(&note(
                "item/agentMessage/delta",
                json!({"threadId":"t","turnId":"u","itemId":"m2","delta":"All fixed."}),
            ))
            .unwrap();

        // 4. Interactive user input + MCP elicitation + serverRequest/resolved.
        session
            .receive(&json!({
                "id": 91,
                "method": "item/tool/requestUserInput",
                "params": {
                    "threadId": "t",
                    "turnId": "u",
                    "itemId": "ui-1",
                    "isBlocking": true,
                    "questions": [{
                        "id": "q1",
                        "header": "Mode",
                        "question": "Which mode?",
                        "options": [{ "label": "Fast", "description": "Quick pass" }]
                    }]
                }
            }))
            .unwrap();
        session
            .receive(&json!({
                "id": 92,
                "method": "mcpServer/elicitation/request",
                "params": {
                    "serverName": "docs",
                    "threadId": "t",
                    "turnId": "u",
                    "mode": "form",
                    "message": "Provide docs version",
                    "requestedSchema": {
                        "type": "object",
                        "properties": { "version": { "type": "string" } },
                        "required": ["version"]
                    }
                }
            }))
            .unwrap();
        session
            .receive(&note(
                "serverRequest/resolved",
                json!({"threadId": "t", "requestId": 92}),
            ))
            .unwrap();

        let mut answers = HashMap::new();
        answers.insert("q1".into(), vec!["Fast".into()]);
        session.respond_user_input(&json!(91), &answers).unwrap();
        // Responding to an already-resolved request is safely ignored.
        session
            .respond_elicitation(&json!(92), &ElicitationResponse::Decline)
            .unwrap();

        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::PlanUpdated { explanation, steps }
                if explanation.as_deref() == Some("Auditing Codex pane")
                    && steps.len() == 2
                    && steps[0].status == PlanStatus::Completed
                    && steps[1].status == PlanStatus::InProgress
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::SubagentsUpdated(list)
                if list.iter().any(|s| s.id == "sub-thread-1"
                    && s.model.as_deref() == Some("gpt-5.4")
                    && s.reasoning.as_deref() == Some("High"))
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::SubagentsUpdated(list)
                if list.iter().any(|s| s.id == "sub-thread-1"
                    && s.output.as_deref() == Some("Found 3 missing handlers in codex.rs"))
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ToolFinished { info, failed: false }
                if info.id == "collab-1"
                    && info.output_preview.as_deref() == Some("Found 3 missing handlers in codex.rs")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ProgressDelta { id, delta } if id == "m1" && delta == "Checking tests..."
        )));
        assert!(events.contains(&CodexEvent::MessageDelta("All fixed.".into())));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::UserInputRequested(req) if req.request_id == json!(91)
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CodexEvent::ElicitationRequested(req) if req.request_id == json!(92)
        )));
        assert!(events.contains(&CodexEvent::ServerRequestResolved(json!(92))));
        assert_eq!(
            frames(&session).last().unwrap(),
            &json!({"id": 91, "result": {"answers": {"q1": {"answers": ["Fast"]}}}})
        );

        // 5. Rich quick-question objects with header/description parse cleanly.
        let qq = parse_quick_questions(&json!({
            "questions": [
                {
                    "header": "Target",
                    "question": "Which branch?",
                    "options": [
                        { "label": "main", "description": "Default branch" },
                        "staging"
                    ]
                }
            ]
        }));
        assert_eq!(qq.len(), 1);
        assert_eq!(qq[0].header, "Target");
        assert_eq!(qq[0].title, "Which branch?");
        assert_eq!(qq[0].options.len(), 2);
        assert_eq!(
            qq[0].options[0].description.as_deref(),
            Some("Default branch")
        );
        assert_eq!(qq[0].options[1].label, "staging");
    }
}
