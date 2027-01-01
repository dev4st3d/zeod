//! Embedded loopback Streamable HTTP MCP server for project-scoped Agent <-> Agent control.
//! Never binds externally, never logs tokens, and revokes each pane's token on drop.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::capabilities::Server;
use super::codex::CodexAccess;

pub(crate) const BRIDGE_SERVER_NAME: &str = "zeod";
pub(crate) const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const CODEX_TOOL_TIMEOUT_SECS: u64 = 300;
const DEFAULT_WAIT_READY_SECS: u64 = 20;
const MAX_WAIT_READY_SECS: u64 = 60;
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 120;
const MAX_TURN_TIMEOUT_SECS: u64 = 240;
const DEFAULT_LAST_TURNS: usize = 3;
const MAX_LAST_TURNS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentProvider {
    Agy,
    Codex,
}

impl AgentProvider {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Codex => "codex",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agy" | "antigravity" => Some(Self::Agy),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentStatus {
    Starting,
    Idle,
    Working,
    NeedsInput,
    Offline,
}

impl AgentStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Idle => "idle",
            Self::Working => "working",
            Self::NeedsInput => "needs_input",
            Self::Offline => "offline",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnState {
    Working,
    NeedsInput,
    Completed,
    Stopped,
    Failed,
}

impl TurnState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsInput => "needs_input",
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    pub(crate) const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnSnapshot {
    pub(crate) id: u64,
    pub(crate) status: TurnState,
    pub(crate) prompt: String,
    pub(crate) reply: String,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkerModel {
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
}

impl WorkerModel {
    fn parse(args: &Value) -> Result<Option<Self>, String> {
        let id = |key: &str| {
            args.get(key)
                .map(|value| {
                    value
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| format!("Expected a non-empty '{key}' ID."))
                })
                .transpose()
        };
        let model = id("model")?;
        let effort = id("reasoning_effort")?;
        Ok((model.is_some() || effort.is_some()).then_some(Self { model, effort }))
    }
}

#[derive(Default)]
pub(crate) enum ModelSetup {
    #[default]
    Ready,
    Pending(WorkerModel),
    Failed(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BridgeCommand {
    ListAgents,
    ListAgentModels {
        provider: Option<AgentProvider>,
    },
    SpawnAgent {
        provider: AgentProvider,
        access: Option<CodexAccess>,
        selection: Option<WorkerModel>,
        wait_ready_secs: u64,
    },
    SendMessage {
        agent_id: Option<u64>,
        provider: Option<AgentProvider>,
        access: Option<CodexAccess>,
        selection: Option<WorkerModel>,
        message: String,
        wait: bool,
        timeout_secs: u64,
    },
    WaitForAgent {
        agent_id: u64,
        timeout_secs: u64,
    },
    ReadAgent {
        agent_id: u64,
        last_turns: usize,
    },
    StopAgent {
        agent_id: u64,
        close: bool,
    },
}

impl BridgeCommand {
    fn wait_budget(&self) -> Duration {
        let secs = match self {
            Self::SpawnAgent {
                wait_ready_secs, ..
            } => wait_ready_secs.saturating_add(15),
            Self::SendMessage {
                wait: true,
                timeout_secs,
                ..
            }
            | Self::WaitForAgent { timeout_secs, .. } => timeout_secs.saturating_add(15),
            Self::ListAgents
            | Self::ListAgentModels { .. }
            | Self::SendMessage { wait: false, .. }
            | Self::ReadAgent { .. }
            | Self::StopAgent { .. } => 30,
        };
        Duration::from_secs(secs)
    }
}

#[derive(Debug)]
pub(crate) struct BridgeResponse {
    pub(crate) is_error: bool,
    pub(crate) data: Value,
}

impl BridgeResponse {
    pub(crate) fn ok(data: Value) -> Self {
        Self {
            is_error: false,
            data,
        }
    }

    pub(crate) fn err(message: impl Into<String>) -> Self {
        Self {
            is_error: true,
            data: json!({ "error": message.into() }),
        }
    }
}

pub(crate) struct BridgeRequest {
    pub(crate) caller_id: u64,
    pub(crate) caller_provider: AgentProvider,
    pub(crate) command: BridgeCommand,
    pub(crate) reply_tx: mpsc::SyncSender<BridgeResponse>,
}

#[derive(Clone)]
struct Route {
    pane_id: u64,
    provider: AgentProvider,
    tx: async_channel::Sender<BridgeRequest>,
}

pub(crate) struct AgentBridge {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    shutdown: Arc<AtomicBool>,
}

pub(crate) struct BridgeRegistration {
    bridge: Arc<AgentBridge>,
    token: String,
    url: String,
}

impl BridgeRegistration {
    pub(crate) fn server(&self) -> Server {
        Server::internal_http(
            BRIDGE_SERVER_NAME,
            self.url.clone(),
            CODEX_TOOL_TIMEOUT_SECS,
        )
    }

    #[cfg(test)]
    pub(crate) fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        if let Ok(mut routes) = self.bridge.routes.lock() {
            routes.remove(&self.token);
        }
    }
}

impl AgentBridge {
    pub(crate) fn global() -> Result<Arc<Self>, String> {
        static GLOBAL: OnceLock<Result<Arc<AgentBridge>, String>> = OnceLock::new();
        GLOBAL.get_or_init(Self::start).clone()
    }

    pub(crate) fn start() -> Result<Arc<Self>, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Could not bind local agent bridge: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("Could not inspect local agent bridge address: {e}"))?;
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let bridge = Arc::new(Self {
            addr,
            routes: Arc::clone(&routes),
            shutdown: Arc::clone(&shutdown),
        });

        let accept_routes = Arc::clone(&routes);
        let accept_shutdown = Arc::clone(&shutdown);
        let port = addr.port();
        thread::Builder::new()
            .name("zeod-agent-mcp".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let conn_routes = Arc::clone(&accept_routes);
                    let _ = thread::Builder::new()
                        .name("zeod-agent-mcp-req".into())
                        .spawn(move || handle_connection(stream, port, &conn_routes));
                }
            })
            .map_err(|e| format!("Could not start local agent bridge thread: {e}"))?;

        Ok(bridge)
    }

    pub(crate) fn register(
        self: &Arc<Self>,
        pane_id: u64,
        provider: AgentProvider,
        tx: async_channel::Sender<BridgeRequest>,
    ) -> BridgeRegistration {
        let token = generate_token();
        let url = format!("http://127.0.0.1:{}/mcp/{token}", self.addr.port());
        if let Ok(mut routes) = self.routes.lock() {
            routes.insert(
                token.clone(),
                Route {
                    pane_id,
                    provider,
                    tx,
                },
            );
        }
        BridgeRegistration {
            bridge: Arc::clone(self),
            token,
            url,
        }
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
    }
}

fn generate_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    // Combine four independent OS-seeded SipHash states for 256 bits of unguessable token material.
    let mut out = String::with_capacity(64);
    for i in 0..4u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(seq);
        h.write_u64(pid);
        h.write_u128(nanos);
        h.write_u64(i);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn handle_connection(
    mut stream: TcpStream,
    port: u16,
    routes: &Arc<Mutex<HashMap<String, Route>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let req = match read_http_request(&mut stream) {
        Ok(Some(req)) => req,
        Ok(None) => return,
        Err(status) => {
            let _ = write_http_response(&mut stream, status, None, &[], "text/plain");
            return;
        }
    };

    if let Some(host) = req.headers.get("host")
        && !is_allowed_host(host, port)
    {
        let _ = write_http_response(&mut stream, "403 Forbidden", None, &[], "text/plain");
        return;
    }

    if let Some(origin) = req.headers.get("origin")
        && !is_allowed_origin(origin)
    {
        let _ = write_http_response(&mut stream, "403 Forbidden", None, &[], "text/plain");
        return;
    }

    let Some(token) = req.path.strip_prefix("/mcp/") else {
        let _ = write_http_response(&mut stream, "404 Not Found", None, &[], "text/plain");
        return;
    };
    if token.is_empty() || token.contains('/') {
        let _ = write_http_response(&mut stream, "404 Not Found", None, &[], "text/plain");
        return;
    }

    let route = routes.lock().ok().and_then(|map| map.get(token).cloned());
    let Some(route) = route else {
        let _ = write_http_response(&mut stream, "404 Not Found", None, &[], "text/plain");
        return;
    };

    match req.method.as_str() {
        "GET" => {
            let _ = write_http_response(
                &mut stream,
                "405 Method Not Allowed",
                Some(("Allow", "POST, DELETE")),
                &[],
                "text/plain",
            );
        }
        "DELETE" => {
            let _ = write_http_response(
                &mut stream,
                "200 OK",
                Some(("Mcp-Session-Id", token)),
                &[],
                "text/plain",
            );
        }
        "POST" => {
            let wants_sse = req.headers.get("accept").is_some_and(|accept| {
                let lower = accept.to_ascii_lowercase();
                lower.contains("text/event-stream")
                    && !lower.contains("application/json")
                    && !lower.contains("*/*")
            });
            let payload: Value = match serde_json::from_slice::<Value>(&req.body) {
                Ok(v) if v.is_object() => v,
                _ => {
                    let err = json_rpc_error(Value::Null, -32700, "Invalid JSON-RPC payload");
                    let _ = send_mcp_json(&mut stream, token, &err, wants_sse);
                    return;
                }
            };
            let Some(reply) = handle_json_rpc(&payload, &route) else {
                let _ = write_http_response(
                    &mut stream,
                    "202 Accepted",
                    Some(("Mcp-Session-Id", token)),
                    &[],
                    "text/plain",
                );
                return;
            };
            let _ = send_mcp_json(&mut stream, token, &reply, wants_sse);
        }
        _ => {
            let _ = write_http_response(
                &mut stream,
                "405 Method Not Allowed",
                Some(("Allow", "POST, DELETE")),
                &[],
                "text/plain",
            );
        }
    }
}

fn is_allowed_host(host: &str, port: u16) -> bool {
    let host = host.trim().to_ascii_lowercase();
    host == format!("127.0.0.1:{port}")
        || host == format!("localhost:{port}")
        || host == "127.0.0.1"
        || host == "localhost"
}

fn is_allowed_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return true;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>, &'static str> {
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|_| "500 Internal Server Error")?,
    );
    let Some(request_line) = read_bounded_line(&mut reader, 4096)? else {
        return Ok(None);
    };
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return Err("400 Bad Request");
    };
    let Some(raw_target) = parts.next() else {
        return Err("400 Bad Request");
    };
    let path = raw_target
        .split_once('?')
        .map_or(raw_target, |(path, _)| path)
        .to_owned();

    let mut headers = HashMap::new();
    let mut total_header_bytes = request_line.len();
    loop {
        let Some(line) = read_bounded_line(&mut reader, 4096)? else {
            return Err("400 Bad Request");
        };
        if line.is_empty() {
            break;
        }
        total_header_bytes += line.len();
        if total_header_bytes > MAX_HEADER_BYTES {
            return Err("431 Request Header Fields Too Large");
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }

    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(len_str) = headers.get("content-length") {
        let len: usize = len_str.parse().map_err(|_| "400 Bad Request")?;
        if len > MAX_BODY_BYTES {
            return Err("413 Payload Too Large");
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|_| "400 Bad Request")?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(HttpRequest {
        method: method.to_owned(),
        path,
        headers,
        body,
    }))
}

fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    max: usize,
) -> Result<Option<String>, &'static str> {
    let mut buf = Vec::new();
    let n = Read::take(reader, (max + 1) as u64)
        .read_until(b'\n', &mut buf)
        .map_err(|_| "400 Bad Request")?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > max {
        return Err("431 Request Header Fields Too Large");
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| "400 Bad Request")
}

fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    loop {
        let Some(size_line) = read_bounded_line(reader, 256)? else {
            return Err("400 Bad Request");
        };
        let size_hex = size_line
            .split_once(';')
            .map_or(size_line.as_str(), |(s, _)| s)
            .trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| "400 Bad Request")?;
        if size == 0 {
            // Drain trailing headers until empty line.
            while let Some(trailer) = read_bounded_line(reader, 4096)? {
                if trailer.is_empty() {
                    break;
                }
            }
            return Ok(out);
        }
        if out.len().saturating_add(size) > MAX_BODY_BYTES {
            return Err("413 Payload Too Large");
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|_| "400 Bad Request")?;
        let _ = read_bounded_line(reader, 4)?;
    }
}

fn send_mcp_json(
    stream: &mut TcpStream,
    token: &str,
    payload: &Value,
    sse: bool,
) -> io::Result<()> {
    let serialized = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    if sse {
        let mut frame = Vec::with_capacity(serialized.len() + 32);
        frame.extend_from_slice(b"event: message\ndata: ");
        frame.extend_from_slice(&serialized);
        frame.extend_from_slice(b"\n\n");
        write_http_response(
            stream,
            "200 OK",
            Some(("Mcp-Session-Id", token)),
            &frame,
            "text/event-stream",
        )
    } else {
        write_http_response(
            stream,
            "200 OK",
            Some(("Mcp-Session-Id", token)),
            &serialized,
            "application/json; charset=utf-8",
        )
    }
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    extra_header: Option<(&str, &str)>,
    body: &[u8],
    content_type: &str,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    if let Some((name, value)) = extra_header {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

fn json_rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn json_rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn handle_json_rpc(msg: &Value, route: &Route) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id").cloned();

    // JSON-RPC notification (no id): acknowledge with 202 Accepted.
    let id = id?;
    let Some(method) = method else {
        return Some(json_rpc_error(id, -32600, "Missing JSON-RPC method"));
    };
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let negotiated = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| {
                    v.len() == 10
                        && (v.starts_with("2024-")
                            || v.starts_with("2025-")
                            || v.starts_with("2026-"))
                })
                .unwrap_or("2025-03-26");
            Some(json_rpc_result(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": BRIDGE_SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Zeod Agent Bridge connects AGY and Codex tabs in the current project. Use list_agents to inspect tabs and list_agent_models for model and reasoning_effort IDs. Pass those IDs to spawn_agent or send_message. Use spawn_agent to open an auto-mode worker, send_message for conversation (wait=true) or parallel work (wait=false), wait_for_agent to collect results, read_agent to inspect recent turns, and stop_agent to interrupt or close a worker you spawned."
                }),
            ))
        }
        "ping" | "logging/setLevel" => Some(json_rpc_result(id, json!({}))),
        "resources/list" => Some(json_rpc_result(id, json!({ "resources": [] }))),
        "prompts/list" => Some(json_rpc_result(id, json!({ "prompts": [] }))),
        "tools/list" => Some(json_rpc_result(id, json!({ "tools": tool_schemas() }))),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let response = match parse_tool_call(name, &args) {
                Ok(command) => dispatch_to_workspace(route, command),
                Err(message) => BridgeResponse::err(message),
            };
            let text = serde_json::to_string_pretty(&response.data)
                .unwrap_or_else(|_| response.data.to_string());
            Some(json_rpc_result(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": response.is_error,
                }),
            ))
        }
        _ => Some(json_rpc_error(id, -32601, "Method not found")),
    }
}

fn dispatch_to_workspace(route: &Route, command: BridgeCommand) -> BridgeResponse {
    let budget = command.wait_budget();
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let req = BridgeRequest {
        caller_id: route.pane_id,
        caller_provider: route.provider,
        command,
        reply_tx,
    };
    if route.tx.send_blocking(req).is_err() {
        return BridgeResponse::err("Project workspace is no longer active.");
    }
    match reply_rx.recv_timeout(budget) {
        Ok(resp) => resp,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            BridgeResponse::err("Timed out waiting for workspace response.")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            BridgeResponse::err("Workspace closed before the request completed.")
        }
    }
}

fn parse_access(args: &Value) -> Result<Option<CodexAccess>, String> {
    match args.get("access").and_then(Value::as_str) {
        None => Ok(None),
        Some("workspace_write") => Ok(Some(CodexAccess::WorkspaceWrite)),
        Some("read_only") => Ok(Some(CodexAccess::ReadOnly)),
        Some(_) => Err("Invalid 'access'. Use 'workspace_write' or 'read_only'.".into()),
    }
}

fn parse_tool_call(name: &str, args: &Value) -> Result<BridgeCommand, String> {
    match name {
        "list_agents" => Ok(BridgeCommand::ListAgents),
        "list_agent_models" => {
            let provider = args
                .get("provider")
                .map(|v| {
                    v.as_str()
                        .and_then(AgentProvider::parse)
                        .ok_or("Invalid 'provider'. Use 'agy' or 'codex'.")
                })
                .transpose()?;
            Ok(BridgeCommand::ListAgentModels { provider })
        }
        "spawn_agent" => {
            let provider = args
                .get("provider")
                .and_then(Value::as_str)
                .and_then(AgentProvider::parse)
                .ok_or_else(|| "Required 'provider' must be 'agy' or 'codex'.".to_owned())?;
            let access = parse_access(args)?;
            let wait_ready_secs = args
                .get("wait_ready_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_WAIT_READY_SECS)
                .min(MAX_WAIT_READY_SECS);
            Ok(BridgeCommand::SpawnAgent {
                provider,
                access,
                selection: WorkerModel::parse(args)?,
                wait_ready_secs,
            })
        }
        "send_message" => {
            let agent_id = args.get("agent_id").and_then(Value::as_u64);
            let provider = match args.get("provider").and_then(Value::as_str) {
                Some(raw) => Some(
                    AgentProvider::parse(raw)
                        .ok_or_else(|| "Invalid 'provider'. Use 'agy' or 'codex'.".to_owned())?,
                ),
                None => None,
            };
            if agent_id.is_none() && provider.is_none() {
                return Err(
                    "Provide either 'agent_id' (an open peer tab) or 'provider' ('agy' or 'codex') to spawn a fresh agent."
                        .into(),
                );
            }
            let access = parse_access(args)?;
            let message = args
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if message.is_empty() {
                return Err("Required 'message' must be non-empty.".into());
            }
            if message.len() > MAX_MESSAGE_BYTES {
                return Err(format!(
                    "Message exceeds the {MAX_MESSAGE_BYTES}-byte limit."
                ));
            }
            let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TURN_TIMEOUT_SECS)
                .clamp(1, MAX_TURN_TIMEOUT_SECS);
            Ok(BridgeCommand::SendMessage {
                agent_id,
                provider,
                access,
                selection: WorkerModel::parse(args)?,
                message: message.to_owned(),
                wait,
                timeout_secs,
            })
        }
        "wait_for_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_u64)
                .ok_or_else(|| "Required 'agent_id' must be a positive integer.".to_owned())?;
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TURN_TIMEOUT_SECS)
                .clamp(1, MAX_TURN_TIMEOUT_SECS);
            Ok(BridgeCommand::WaitForAgent {
                agent_id,
                timeout_secs,
            })
        }
        "read_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_u64)
                .ok_or_else(|| "Required 'agent_id' must be a positive integer.".to_owned())?;
            let last_turns = args
                .get("last_turns")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_LAST_TURNS)
                .clamp(1, MAX_LAST_TURNS);
            Ok(BridgeCommand::ReadAgent {
                agent_id,
                last_turns,
            })
        }
        "stop_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_u64)
                .ok_or_else(|| "Required 'agent_id' must be a positive integer.".to_owned())?;
            let close = args.get("close").and_then(Value::as_bool).unwrap_or(false);
            Ok(BridgeCommand::StopAgent { agent_id, close })
        }
        _ => Err(format!("Unknown tool '{name}'.")),
    }
}

fn tool_schemas() -> Value {
    let read_only = json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let local_action = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "openWorldHint": false
    });
    let model = json!({
        "type": "string",
        "description": "Exact model ID from list_agent_models. Only for new workers or workers you spawned. Omit to keep the worker's selection."
    });
    let effort = json!({
        "type": "string",
        "description": "Reasoning effort ID supported by the selected model, from list_agent_models. Only for new workers or workers you spawned."
    });
    json!([
        {
            "name": "list_agents",
            "description": "List open project agents with id, provider, title, model, reasoning_effort, status and turn count.",
            "annotations": read_only,
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "list_agent_models",
            "description": "Read the live model picker for open project agents. Use the returned IDs in spawn_agent or send_message. If the provider is not open, call spawn_agent first, then select on send_message with its agent_id.",
            "annotations": read_only,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "enum": ["agy", "codex"] }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "spawn_agent",
            "description": "Open a fresh AGY or Codex worker tab in the current project in auto mode so you can collaborate or delegate tasks to it. Spawned workers cannot spawn further agents.",
            "annotations": local_action,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": {
                        "type": "string",
                        "enum": ["agy", "codex"],
                        "description": "Which agent provider to open."
                    },
                    "model": model,
                    "reasoning_effort": effort,
                    "access": {
                        "type": "string",
                        "enum": ["workspace_write", "read_only"],
                        "description": "Workspace access for a spawned Codex worker. Defaults to workspace_write."
                    },
                    "wait_ready_secs": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 60,
                        "description": "Seconds to wait for the new agent to connect before returning (default 20)."
                    }
                },
                "required": ["provider"],
                "additionalProperties": false
            }
        },
        {
            "name": "send_message",
            "description": "Send a message to another agent tab in this project. Pass agent_id to continue an existing conversation, or omit agent_id and pass provider ('agy' or 'codex') to spawn a fresh worker automatically. Set wait=true (default) for synchronous back-and-forth replies, or wait=false to dispatch parallel work and collect replies later with wait_for_agent.",
            "annotations": local_action,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Target peer agent tab ID from list_agents or spawn_agent."
                    },
                    "provider": {
                        "type": "string",
                        "enum": ["agy", "codex"],
                        "description": "Provider to spawn automatically when agent_id is omitted."
                    },
                    "model": model,
                    "reasoning_effort": effort,
                    "access": {
                        "type": "string",
                        "enum": ["workspace_write", "read_only"],
                        "description": "Workspace access when auto-spawning a Codex worker (default workspace_write)."
                    },
                    "message": {
                        "type": "string",
                        "description": "Prompt or follow-up message to send to the peer agent."
                    },
                    "wait": {
                        "type": "boolean",
                        "description": "Wait for the peer agent's reply before returning (default true). Set false for parallel execution."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 240,
                        "description": "Max seconds to wait before returning status='working' so you can call wait_for_agent again (default 120)."
                    }
                },
                "required": ["message"],
                "additionalProperties": false
            }
        },
        {
            "name": "wait_for_agent",
            "description": "Wait for a running peer agent to complete its current turn (or need user input) and return its reply. If the agent is already idle, returns its latest completed reply immediately.",
            "annotations": read_only,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Target peer agent tab ID."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 240,
                        "description": "Max seconds to wait before returning status='working' (default 120)."
                    }
                },
                "required": ["agent_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "read_agent",
            "description": "Read a peer agent's current status and recent conversation turns (prompts, replies, and errors) without sending a new message.",
            "annotations": read_only,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Target peer agent tab ID."
                    },
                    "last_turns": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 20,
                        "description": "How many recent turns to return (default 3)."
                    }
                },
                "required": ["agent_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "stop_agent",
            "description": "Interrupt a peer agent's active turn. Set close=true to also close the tab (only permitted for worker tabs you spawned).",
            "annotations": local_action,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Target peer agent tab ID."
                    },
                    "close": {
                        "type": "boolean",
                        "description": "Also close the tab if it was spawned by you (default false)."
                    }
                },
                "required": ["agent_id"],
                "additionalProperties": false
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_exchange(addr: SocketAddr, raw_request: &str) -> (String, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(raw_request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    fn post_json(url: &str, body: &Value, extra_headers: &str) -> (String, String) {
        let parsed = url::Url::parse(url).unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", parsed.port().unwrap())
            .parse()
            .unwrap();
        let serialized = serde_json::to_string(body).unwrap();
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n{extra_headers}\r\n{serialized}",
            parsed.path(),
            addr.port(),
            serialized.len()
        );
        http_exchange(addr, &req)
    }

    #[test]
    fn mcp_streamable_http_lifecycle_chunked_and_security_guards() {
        let bridge = AgentBridge::start().unwrap();
        let (tx, rx) = async_channel::unbounded::<BridgeRequest>();
        let reg = bridge.register(7, AgentProvider::Agy, tx);
        let url = reg.url().to_owned();

        // 1. Initialize handshake negotiates version and exposes tools capability.
        let (head, body) = post_json(
            &url,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }),
            "",
        );
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("Mcp-Session-Id:"));
        let init: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "zeod");

        // 2. Notification returns 202 Accepted.
        let (head, body) = post_json(
            &url,
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            "",
        );
        assert!(head.starts_with("HTTP/1.1 202 Accepted"));
        assert!(body.is_empty());

        // 3. tools/list advertises all orchestration tools.
        let (_, body) = post_json(
            &url,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            "",
        );
        let listed: Value = serde_json::from_str(&body).unwrap();
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "list_agents",
                "list_agent_models",
                "spawn_agent",
                "send_message",
                "wait_for_agent",
                "read_agent",
                "stop_agent"
            ]
        );

        // 4. Chunked tools/call routes to workspace channel with caller metadata.
        let responder = thread::spawn(move || {
            let req = rx.recv_blocking().unwrap();
            assert_eq!(req.caller_id, 7);
            assert_eq!(req.caller_provider, AgentProvider::Agy);
            assert_eq!(
                req.command,
                BridgeCommand::SendMessage {
                    agent_id: None,
                    provider: Some(AgentProvider::Codex),
                    access: Some(CodexAccess::WorkspaceWrite),
                    selection: Some(WorkerModel {
                        model: Some("sample".into()),
                        effort: Some("high".into()),
                    }),
                    message: "Audit parser".into(),
                    wait: true,
                    timeout_secs: 60,
                }
            );
            let _ = req
                .reply_tx
                .send(BridgeResponse::ok(json!({ "reply": "Looks solid" })));
        });

        let parsed = url::Url::parse(&url).unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", parsed.port().unwrap())
            .parse()
            .unwrap();
        let call_body = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "send_message",
                "arguments": {
                    "provider": "codex",
                    "access": "workspace_write",
                    "model": "sample",
                    "reasoning_effort": "high",
                    "message": "Audit parser",
                    "timeout_secs": 60
                }
            }
        }))
        .unwrap();
        let chunked_req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            parsed.path(),
            addr.port(),
            call_body.len(),
            call_body
        );
        let (head, body) = http_exchange(addr, &chunked_req);
        responder.join().unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        let rpc: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(rpc["result"]["isError"], false);
        assert!(
            rpc["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Looks solid")
        );

        // 5. Cross-origin requests are rejected (403) and GET returns 405.
        let (head, _) = post_json(
            &url,
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }),
            "Origin: https://evil.example\r\n",
        );
        assert!(head.starts_with("HTTP/1.1 403 Forbidden"));

        let get_req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            parsed.path(),
            addr.port()
        );
        let (head, _) = http_exchange(addr, &get_req);
        assert!(head.starts_with("HTTP/1.1 405 Method Not Allowed"));

        // 6. Dropping registration immediately revokes the token (404).
        drop(reg);
        let (head, _) = post_json(
            &url,
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }),
            "",
        );
        assert!(head.starts_with("HTTP/1.1 404 Not Found"));
    }

    #[test]
    fn tool_argument_validation_rejects_invalid_inputs() {
        assert!(parse_tool_call("send_message", &json!({ "message": "hi" })).is_err());
        assert!(
            parse_tool_call(
                "send_message",
                &json!({ "provider": "codex", "message": "  " })
            )
            .is_err()
        );
        assert!(parse_tool_call("spawn_agent", &json!({ "provider": "other" })).is_err());
        for invalid in [json!(" "), json!(false), json!(null)] {
            let spawn = json!({ "provider": "agy", "model": invalid });
            let send = json!({ "agent_id": 7, "reasoning_effort": invalid, "message": "hi" });
            assert!(parse_tool_call("spawn_agent", &spawn).is_err());
            assert!(parse_tool_call("send_message", &send).is_err());
        }
        assert!(
            parse_tool_call(
                "send_message",
                &json!({ "provider": "agy", "message": "x".repeat(MAX_MESSAGE_BYTES + 1) })
            )
            .is_err()
        );
    }
}
