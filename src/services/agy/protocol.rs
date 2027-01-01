//! Agent Client Protocol (ACP) JSON-RPC 2.0 codec and normalized domain types for `agy acp`.

use std::path::Path;

use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthMethod {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentInfo {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) tier_name: Option<String>,
    pub(crate) supports_image: bool,
    pub(crate) supports_embedded_context: bool,
    pub(crate) auth_methods: Vec<AuthMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigChoice {
    pub(crate) value: String,
    pub(crate) name: String,
    pub(crate) description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigOption {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) category: String,
    pub(crate) current_value: String,
    pub(crate) options: Vec<ConfigChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlashCommandInfo {
    pub(crate) name: String,
    pub(crate) description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionSummary {
    pub(crate) session_id: String,
    pub(crate) cwd: String,
    pub(crate) title: String,
    pub(crate) updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UsageInfo {
    pub(crate) used: u64,
    pub(crate) size: u64,
    pub(crate) input_tokens: u64,
    pub(crate) output_tokens: u64,
    pub(crate) thought_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PromptBlock {
    Text(String),
    Image {
        mime_type: String,
        base64_data: String,
    },
    Resource {
        uri: String,
        mime_type: String,
        text: String,
    },
}

impl PromptBlock {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => json!({ "type": "text", "text": text }),
            Self::Image {
                mime_type,
                base64_data,
            } => json!({
                "type": "image",
                "mimeType": mime_type,
                "data": base64_data,
            }),
            Self::Resource {
                uri,
                mime_type,
                text,
            } => json!({
                "type": "resource",
                "resource": {
                    "uri": uri,
                    "mimeType": mime_type,
                    "text": text,
                }
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl ToolCallStatus {
    fn from_str(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "in_progress" | "running" => Self::InProgress,
            "completed" | "done" => Self::Completed,
            "failed" | "error" | "cancelled" | "canceled" => Self::Failed,
            _ => Self::InProgress,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolCallKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

impl ToolCallKind {
    fn from_str(s: &str) -> Self {
        match s {
            "read" => Self::Read,
            "edit" | "write" => Self::Edit,
            "delete" => Self::Delete,
            "move" => Self::Move,
            "search" => Self::Search,
            "execute" | "command" => Self::Execute,
            "think" => Self::Think,
            "fetch" => Self::Fetch,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanStatus {
    Pending,
    InProgress,
    Completed,
    Skipped,
    Failed,
}

impl PlanStatus {
    fn from_str(s: &str) -> Self {
        match s {
            "completed" | "done" => Self::Completed,
            "in_progress" | "running" => Self::InProgress,
            "skipped" => Self::Skipped,
            "failed" | "error" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanEntry {
    pub(crate) content: String,
    pub(crate) status: PlanStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EditStat {
    pub(crate) path: String,
    pub(crate) added: usize,
    pub(crate) removed: usize,
    pub(crate) preview: Vec<EditLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditLine {
    Removed(String),
    Added(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TestSummary {
    pub(crate) passed: usize,
    pub(crate) failed: usize,
    pub(crate) failed_name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubagentStatus {
    Active,
    Failed,
    Completed,
    Stopped,
}

impl SubagentStatus {
    /// Display priority: active subagents first, then failures, then completed, then stopped.
    pub(crate) const fn precedence(self) -> u8 {
        match self {
            Self::Active => 0,
            Self::Failed => 1,
            Self::Completed => 2,
            Self::Stopped => 3,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Failed => "Failed",
            Self::Completed => "Done",
            Self::Stopped => "Stopped",
        }
    }

    pub(crate) const fn section_title(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Failed => "Failed",
            Self::Completed => "Completed",
            Self::Stopped => "Stopped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubagentSpawn {
    pub(crate) id: String,
    pub(crate) conversation_id: Option<String>,
    pub(crate) role: String,
    pub(crate) agent_type: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
    pub(crate) detail: String,
    pub(crate) failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubagentSync {
    pub(crate) updates: Vec<(String, SubagentStatus)>,
    pub(crate) none_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubagentEvent {
    Spawn(Vec<SubagentSpawn>),
    StopIds(Vec<String>),
    StopAll,
    SyncStates(SubagentSync),
    MessageSent {
        recipient: String,
    },
    ModelChanged {
        name: String,
        model: String,
        reasoning: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolCallUpdate {
    pub(crate) tool_call_id: String,
    pub(crate) name: String,
    pub(crate) kind: ToolCallKind,
    pub(crate) title: String,
    pub(crate) status: ToolCallStatus,
    pub(crate) locations: Vec<String>,
    pub(crate) output_preview: Option<String>,
    pub(crate) subagent_event: Option<SubagentEvent>,
    pub(crate) subagent_conversation_id: Option<String>,
    pub(crate) subagent_sync: Option<SubagentSync>,
    pub(crate) plan_steps: Option<Vec<PlanEntry>>,
    pub(crate) edit_stat: Option<EditStat>,
    pub(crate) test_summary: Option<TestSummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other,
}

impl PermissionOptionKind {
    fn from_str(s: &str) -> Self {
        match s {
            "allow_once" => Self::AllowOnce,
            "allow_always" => Self::AllowAlways,
            "reject_once" => Self::RejectOnce,
            "reject_always" => Self::RejectAlways,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PermissionOption {
    pub(crate) option_id: String,
    pub(crate) name: String,
    pub(crate) kind: PermissionOptionKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PermissionRequest {
    pub(crate) request_id: Value,
    pub(crate) session_id: String,
    pub(crate) tool_call_id: Option<String>,
    pub(crate) tool_name: String,
    pub(crate) mcp_server: Option<String>,
    pub(crate) title: String,
    pub(crate) detail: Option<String>,
    pub(crate) options: Vec<PermissionOption>,
}

impl PermissionRequest {
    pub(crate) fn allow_option_id(&self) -> Option<&str> {
        self.options
            .iter()
            .find(|o| o.kind == PermissionOptionKind::AllowAlways)
            .or_else(|| {
                self.options
                    .iter()
                    .find(|o| o.kind == PermissionOptionKind::AllowOnce)
            })
            .or_else(|| {
                self.options.iter().find(|o| {
                    let id = o.option_id.to_ascii_lowercase();
                    let name = o.name.to_ascii_lowercase();
                    id.starts_with("allow")
                        || id.starts_with("approve")
                        || name.starts_with("allow")
                        || name.starts_with("approve")
                })
            })
            .map(|o| o.option_id.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PermissionOutcome {
    Selected(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionOpened {
    pub(crate) session_id: String,
    pub(crate) config_options: Vec<ConfigOption>,
    pub(crate) current_mode: Option<String>,
    pub(crate) tier_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubagentStatusUpdate {
    pub(crate) id: String,
    pub(crate) role: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) status: SubagentStatus,
    pub(crate) output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionUpdate {
    UserMessageChunk(String),
    AgentThoughtChunk(String),
    AgentProgressChunk(String),
    AgentMessageChunk(String),
    ToolCall(ToolCallUpdate),
    ToolCallDelta(ToolCallUpdate),
    Plan {
        explanation: Option<String>,
        entries: Vec<PlanEntry>,
    },
    SubagentUpdate(SubagentStatusUpdate),
    Notice(String),
    AvailableCommands(Vec<SlashCommandInfo>),
    ConfigOptions(Vec<ConfigOption>),
    CurrentMode(String),
    SessionInfo {
        title: Option<String>,
    },
    Usage(UsageInfo),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IncomingMessage {
    Response {
        id: u64,
        result: Result<Value, RpcError>,
    },
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
}

impl RpcError {
    pub(crate) fn is_auth_required(&self) -> bool {
        self.code == -32000
            || self.message.to_ascii_lowercase().contains("auth")
            || self.message.to_ascii_lowercase().contains("sign in")
            || self.message.to_ascii_lowercase().contains("login")
    }
}

pub(crate) fn request_json(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

pub(crate) fn notification_json(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

pub(crate) fn permission_response_json(id: &Value, outcome: &PermissionOutcome) -> Value {
    let outcome_obj = match outcome {
        PermissionOutcome::Selected(option_id) => json!({
            "outcome": "selected",
            "optionId": option_id,
        }),
        PermissionOutcome::Cancelled => json!({
            "outcome": "cancelled",
        }),
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "outcome": outcome_obj,
        }
    })
}

pub(crate) fn unsupported_method_response(id: &Value, method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32601,
            "message": format!("Unsupported client method: {method}"),
        }
    })
}

pub(crate) fn parse_incoming_line(line: &str) -> Option<IncomingMessage> {
    let value: Value = serde_json::from_str(line).ok()?;
    let obj = value.as_object()?;
    if let Some(method) = obj.get("method").and_then(Value::as_str) {
        let params = obj
            .get("params")
            .cloned()
            .unwrap_or(Value::Object(Map::new()));
        if let Some(id) = obj.get("id") {
            return Some(IncomingMessage::ServerRequest {
                id: id.clone(),
                method: method.to_owned(),
                params,
            });
        }
        return Some(IncomingMessage::Notification {
            method: method.to_owned(),
            params,
        });
    }
    let id = obj.get("id").and_then(Value::as_u64)?;
    if let Some(err) = obj.get("error").and_then(Value::as_object) {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Request failed")
            .to_owned();
        return Some(IncomingMessage::Response {
            id,
            result: Err(RpcError { code, message }),
        });
    }
    let result = obj
        .get("result")
        .cloned()
        .unwrap_or(Value::Object(Map::new()));
    Some(IncomingMessage::Response {
        id,
        result: Ok(result),
    })
}

pub(crate) fn parse_initialize_result(result: &Value) -> AgentInfo {
    let info = result.get("agentInfo");
    let caps = result.get("agentCapabilities");
    let prompt_caps = caps.and_then(|c| c.get("promptCapabilities"));
    let auth_methods = result
        .get("authMethods")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(AuthMethod {
                        id: item.get("id")?.as_str()?.to_owned(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Sign in")
                            .to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    AgentInfo {
        name: info
            .and_then(|i| i.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("Antigravity")
            .to_owned(),
        version: info
            .and_then(|i| i.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        tier_name: None,
        supports_image: prompt_caps
            .and_then(|p| p.get("image"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        supports_embedded_context: prompt_caps
            .and_then(|p| p.get("embeddedContext"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        auth_methods,
    }
}

pub(crate) fn parse_session_list(result: &Value) -> Vec<SessionSummary> {
    result
        .get("sessions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let session_id = item.get("sessionId")?.as_str()?.to_owned();
                    let cwd = item
                        .get("cwd")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let raw_title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let title = if raw_title.is_empty() {
                        "Untitled conversation".to_owned()
                    } else {
                        raw_title.to_owned()
                    };
                    let updated_at = item
                        .get("updatedAt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    Some(SessionSummary {
                        session_id,
                        cwd,
                        title,
                        updated_at,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn parse_config_options(value: &Value) -> Vec<ConfigOption> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.to_owned();
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let category = item
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let current_value = item
                .get("currentValue")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let options = item
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|o| {
                            let val = o.get("value")?.as_str()?.to_owned();
                            let label = o
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(&val)
                                .to_owned();
                            let description = o
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            Some(ConfigChoice {
                                value: val,
                                name: label,
                                description,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(ConfigOption {
                id,
                name,
                category,
                current_value,
                options,
            })
        })
        .collect()
}

pub(crate) fn parse_session_opened(
    result: &Value,
    fallback_session_id: Option<&str>,
) -> Option<SessionOpened> {
    let session_id = result
        .get("sessionId")
        .and_then(Value::as_str)
        .or(fallback_session_id)?
        .to_owned();
    let config_options = result
        .get("configOptions")
        .map(parse_config_options)
        .unwrap_or_default();
    let current_mode = result
        .get("modes")
        .and_then(|m| m.get("currentModeId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            config_options
                .iter()
                .find(|o| o.id == "mode")
                .map(|o| o.current_value.clone())
        });
    let tier_name = result
        .get("_meta")
        .and_then(|m| m.get("antigravity"))
        .and_then(|a| a.get("tier"))
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(SessionOpened {
        session_id,
        config_options,
        current_mode,
        tier_name,
    })
}

pub(crate) fn parse_permission_request(id: Value, params: &Value) -> Option<PermissionRequest> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let tc = params.get("toolCall");
    let tool_call_id = tc
        .and_then(|t| t.get("toolCallId"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let tool_name = tc
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str)
        .or_else(|| tc.and_then(|t| t.get("kind")).and_then(Value::as_str))
        .unwrap_or("tool")
        .to_owned();
    let title = tc
        .and_then(|t| t.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Approve {tool_name}"));
    let mcp_server = tc.and_then(extract_mcp_server);
    let detail = tc.and_then(extract_tool_detail);
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|o| {
                    let option_id = o.get("optionId")?.as_str()?.to_owned();
                    let name = o
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&option_id)
                        .to_owned();
                    let kind = o
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(PermissionOptionKind::from_str)
                        .unwrap_or(PermissionOptionKind::Other);
                    Some(PermissionOption {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(PermissionRequest {
        request_id: id,
        session_id,
        tool_call_id,
        tool_name,
        mcp_server,
        title,
        detail,
        options,
    })
}

fn extract_mcp_server(tc: &Value) -> Option<String> {
    for container in [tc.get("rawInput"), tc.get("args")].into_iter().flatten() {
        for key in ["ServerName", "serverName", "server_name", "server"] {
            if let Some(name) = container
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(name.to_owned());
            }
        }
    }
    if let Some(name) = tc.get("name").and_then(Value::as_str)
        && let Some(rest) = name.strip_prefix("mcp__")
        && let Some((server, _)) = rest.split_once("__")
        && !server.is_empty()
    {
        return Some(server.to_owned());
    }
    None
}

pub(crate) fn parse_session_update(
    params: &Value,
    workspace: &Path,
) -> Option<(String, SessionUpdate)> {
    let session_id = params.get("sessionId")?.as_str()?.to_owned();
    let update = params.get("update")?;
    let kind = update.get("sessionUpdate")?.as_str()?;
    let parsed = match kind {
        "user_message_chunk" => {
            let text = extract_chunk_text(update)?;
            SessionUpdate::UserMessageChunk(text)
        }
        "agent_thought_chunk" => {
            let text = extract_chunk_text(update)?;
            SessionUpdate::AgentThoughtChunk(text)
        }
        "agent_message_chunk" => {
            let text = extract_chunk_text(update)?;
            let phase = update
                .get("phase")
                .or_else(|| update.get("_meta").and_then(|m| m.get("phase")))
                .or_else(|| update.get("content").and_then(|c| c.get("phase")))
                .and_then(Value::as_str);
            if phase == Some("commentary") {
                SessionUpdate::AgentProgressChunk(text)
            } else {
                SessionUpdate::AgentMessageChunk(text)
            }
        }
        "tool_call" => SessionUpdate::ToolCall(parse_tool_call(update, workspace)?),
        "tool_call_update" => SessionUpdate::ToolCallDelta(parse_tool_call(update, workspace)?),
        "plan" | "plan_update" => {
            let explanation = update
                .get("explanation")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let entries = update
                .get("entries")
                .or_else(|| update.get("steps"))
                .or_else(|| update.get("plan"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            let content = e
                                .get("content")
                                .or_else(|| e.get("title"))
                                .or_else(|| e.get("step"))?
                                .as_str()?
                                .trim()
                                .to_owned();
                            if content.is_empty() {
                                return None;
                            }
                            let status = e
                                .get("status")
                                .and_then(Value::as_str)
                                .map(PlanStatus::from_str)
                                .unwrap_or(PlanStatus::Pending);
                            Some(PlanEntry { content, status })
                        })
                        .collect()
                })
                .unwrap_or_default();
            SessionUpdate::Plan {
                explanation,
                entries,
            }
        }
        "plan_removed" => SessionUpdate::Plan {
            explanation: None,
            entries: Vec::new(),
        },
        "subagent_update" => {
            SessionUpdate::SubagentUpdate(parse_subagent_update(update, workspace)?)
        }
        "notice" => {
            let text = update
                .get("message")
                .or_else(|| update.get("text"))
                .and_then(Value::as_str)
                .or_else(|| {
                    update
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            SessionUpdate::Notice(text)
        }
        "available_commands_update" => {
            let cmds = update
                .get("availableCommands")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let name = c.get("name")?.as_str()?.to_owned();
                            let description = c
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            Some(SlashCommandInfo { name, description })
                        })
                        .collect()
                })
                .unwrap_or_default();
            SessionUpdate::AvailableCommands(cmds)
        }
        "config_option_update" => {
            let opts = update
                .get("configOptions")
                .map(parse_config_options)
                .unwrap_or_default();
            SessionUpdate::ConfigOptions(opts)
        }
        "current_mode_update" => {
            let mode = update.get("currentModeId")?.as_str()?.to_owned();
            SessionUpdate::CurrentMode(mode)
        }
        "session_info_update" => {
            let title = update
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            SessionUpdate::SessionInfo { title }
        }
        "usage_update" => {
            let used = update.get("used").and_then(Value::as_u64).unwrap_or(0);
            let size = update.get("size").and_then(Value::as_u64).unwrap_or(0);
            let turn = update
                .get("_meta")
                .and_then(|m| m.get("antigravity"))
                .and_then(|a| a.get("turnUsage"));
            SessionUpdate::Usage(UsageInfo {
                used,
                size,
                input_tokens: turn
                    .and_then(|t| t.get("inputTokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                output_tokens: turn
                    .and_then(|t| t.get("outputTokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                thought_tokens: turn
                    .and_then(|t| t.get("thoughtTokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            })
        }
        _ => return None,
    };
    Some((session_id, parsed))
}

fn extract_chunk_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    if content.get("type").and_then(Value::as_str) == Some("image") {
        return Some("[Image attachment]".to_owned());
    }
    if let Some(uri) = content
        .get("resource")
        .and_then(|r| r.get("uri"))
        .and_then(Value::as_str)
    {
        return Some(format!("[Context: {uri}]"));
    }
    None
}

fn parse_tool_call(update: &Value, workspace: &Path) -> Option<ToolCallUpdate> {
    let tool_call_id = update.get("toolCallId")?.as_str()?.to_owned();
    let name = update
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let kind = update
        .get("kind")
        .and_then(Value::as_str)
        .map(ToolCallKind::from_str)
        .unwrap_or_else(|| infer_tool_kind(&name));
    let status = update
        .get("status")
        .and_then(Value::as_str)
        .map(ToolCallStatus::from_str)
        .unwrap_or(ToolCallStatus::InProgress);
    let raw_title = update
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let args = update.get("args").or_else(|| update.get("rawInput"));
    let locations = extract_locations(update, args, workspace);
    let title = format_tool_title(&name, kind, &raw_title, &locations, args, workspace);
    let output_preview = if name.starts_with("mcp_") || name.starts_with("mcp.") {
        crate::services::capabilities::tool_preview(args, extract_output_preview(update))
    } else {
        extract_output_preview(update)
    };
    let subagent_conversation_id = if name.is_empty() || name == "invoke_subagent" {
        extract_subagent_conversation_id(update, output_preview.as_deref())
    } else {
        None
    };
    let subagent_event = match name.as_str() {
        "invoke_subagent" => parse_invoke_subagent(
            &tool_call_id,
            status,
            args,
            subagent_conversation_id.as_deref(),
            workspace,
        ),
        "manage_subagents" => {
            parse_manage_subagents(status, args, update, output_preview.as_deref())
        }
        "swarm" => parse_swarm_event(status, args, update, output_preview.as_deref(), workspace),
        "send_message" => parse_send_message(args),
        _ => None,
    };
    let subagent_sync = if name.is_empty() && status == ToolCallStatus::Completed {
        parse_structured_subagent_list(update.get("rawOutput"))
    } else {
        None
    };
    let plan_steps = if name == "update_steps" || name.is_empty() {
        args.and_then(|a| a.get("steps"))
            .and_then(Value::as_array)
            .map(|steps| {
                steps
                    .iter()
                    .filter_map(|s| {
                        let content = s
                            .get("title")
                            .or_else(|| s.get("content"))
                            .or_else(|| s.get("step"))?
                            .as_str()?
                            .trim()
                            .to_owned();
                        if content.is_empty() {
                            return None;
                        }
                        let st = s
                            .get("status")
                            .and_then(Value::as_str)
                            .map(PlanStatus::from_str)
                            .unwrap_or(PlanStatus::Pending);
                        Some(PlanEntry {
                            content,
                            status: st,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty() || name == "update_steps")
    } else {
        None
    };
    let edit_stat = extract_edit_stat(&name, kind, args, &locations, workspace);
    let test_summary = if kind == ToolCallKind::Execute || name == "run_command" {
        output_preview.as_deref().and_then(parse_test_summary)
    } else {
        None
    };
    Some(ToolCallUpdate {
        tool_call_id,
        name,
        kind,
        title,
        status,
        locations,
        output_preview,
        subagent_event,
        subagent_conversation_id,
        subagent_sync,
        plan_steps,
        edit_stat,
        test_summary,
    })
}

const MAX_SWARM_SPAWNS: usize = 64;

fn parse_send_message(args: Option<&Value>) -> Option<SubagentEvent> {
    let recipient = args
        .and_then(|a| a.get("Recipient").or_else(|| a.get("recipient")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(SubagentEvent::MessageSent {
        recipient: recipient.to_owned(),
    })
}

fn parse_invoke_subagent(
    tool_call_id: &str,
    status: ToolCallStatus,
    args: Option<&Value>,
    conversation_id: Option<&str>,
    workspace: &Path,
) -> Option<SubagentEvent> {
    let role = args
        .and_then(|a| {
            a.get("Role")
                .or_else(|| a.get("role"))
                .or_else(|| a.get("name"))
                .or_else(|| a.get("TypeName"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Subagent".to_owned());
    let agent_type = args
        .and_then(|a| a.get("TypeName").or_else(|| a.get("typeName")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&role))
        .map(str::to_owned);
    let (model, reasoning) = parse_subagent_model_and_reasoning(
        args.and_then(|a| a.get("Model").or_else(|| a.get("model")))
            .and_then(Value::as_str),
        extract_reasoning_field(args),
    );
    let detail = args
        .and_then(|a| {
            a.get("Prompt")
                .or_else(|| a.get("prompt"))
                .or_else(|| a.get("brief"))
        })
        .and_then(Value::as_str)
        .map(|p| clean_subagent_detail(p, workspace))
        .unwrap_or_default();
    Some(SubagentEvent::Spawn(vec![SubagentSpawn {
        id: tool_call_id.to_owned(),
        conversation_id: conversation_id.map(str::to_owned),
        role,
        agent_type,
        model,
        reasoning,
        detail,
        failed: status == ToolCallStatus::Failed,
    }]))
}

fn parse_manage_subagents(
    status: ToolCallStatus,
    args: Option<&Value>,
    update: &Value,
    output_preview: Option<&str>,
) -> Option<SubagentEvent> {
    let action = args
        .and_then(|a| a.get("Action").or_else(|| a.get("action")))
        .and_then(Value::as_str)
        .map(str::trim)?;
    if action.eq_ignore_ascii_case("kill_all") {
        return Some(SubagentEvent::StopAll);
    }
    if action.eq_ignore_ascii_case("kill") {
        let ids = args
            .and_then(|a| {
                a.get("ConversationIds")
                    .or_else(|| a.get("conversationIds"))
            })
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return (!ids.is_empty()).then_some(SubagentEvent::StopIds(ids));
    }
    if action.eq_ignore_ascii_case("list") {
        let sync = if status == ToolCallStatus::Completed {
            parse_subagent_list_output(update.get("rawOutput"), output_preview)
        } else {
            SubagentSync {
                updates: Vec::new(),
                none_active: false,
            }
        };
        return Some(SubagentEvent::SyncStates(sync));
    }
    None
}

fn parse_swarm_event(
    status: ToolCallStatus,
    args: Option<&Value>,
    update: &Value,
    output_preview: Option<&str>,
    workspace: &Path,
) -> Option<SubagentEvent> {
    let action = args
        .and_then(|a| a.get("action").or_else(|| a.get("Action")))
        .and_then(Value::as_str)
        .map(str::trim)?;
    if action.eq_ignore_ascii_case("add") {
        let base = args
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("worker");
        let (model, reasoning) = parse_subagent_model_and_reasoning(
            args.and_then(|a| a.get("model").or_else(|| a.get("Model")))
                .and_then(Value::as_str),
            extract_reasoning_field(args),
        );
        let brief = args
            .and_then(|a| a.get("brief"))
            .and_then(Value::as_str)
            .map(|p| clean_subagent_detail(p, workspace))
            .unwrap_or_default();
        let failed = status == ToolCallStatus::Failed;
        let tasks: Vec<String> = args
            .and_then(|a| a.get("tasks"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(MAX_SWARM_SPAWNS)
                    .filter_map(Value::as_str)
                    .map(|t| clean_subagent_detail(t, workspace))
                    .collect()
            })
            .unwrap_or_default();
        let count = args
            .and_then(|a| a.get("n"))
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .clamp(1, MAX_SWARM_SPAWNS as u64) as usize;
        let spawns = if !tasks.is_empty() {
            let mut out = Vec::with_capacity(tasks.len());
            for (i, task) in tasks.into_iter().enumerate() {
                let worker_name = format!("{base}-{}", i + 1);
                let detail = if task.is_empty() { brief.clone() } else { task };
                out.push(SubagentSpawn {
                    id: format!("swarm:{worker_name}"),
                    conversation_id: None,
                    role: worker_name,
                    agent_type: Some("swarm".into()),
                    model: model.clone(),
                    reasoning: reasoning.clone(),
                    detail,
                    failed,
                });
            }
            out
        } else if count > 1 {
            let mut out = Vec::with_capacity(count);
            for i in 1..=count {
                let worker_name = format!("{base}-{i}");
                out.push(SubagentSpawn {
                    id: format!("swarm:{worker_name}"),
                    conversation_id: None,
                    role: worker_name,
                    agent_type: Some("swarm".into()),
                    model: model.clone(),
                    reasoning: reasoning.clone(),
                    detail: brief.clone(),
                    failed,
                });
            }
            out
        } else {
            vec![SubagentSpawn {
                id: format!("swarm:{base}"),
                conversation_id: None,
                role: base.to_owned(),
                agent_type: Some("swarm".into()),
                model,
                reasoning,
                detail: brief,
                failed,
            }]
        };
        return Some(SubagentEvent::Spawn(spawns));
    }
    if action.eq_ignore_ascii_case("kill") {
        let target = args
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        return Some(SubagentEvent::StopIds(vec![target.to_owned()]));
    }
    if action.eq_ignore_ascii_case("status") {
        let sync = if status == ToolCallStatus::Completed {
            parse_subagent_list_output(update.get("rawOutput"), output_preview)
        } else {
            SubagentSync {
                updates: Vec::new(),
                none_active: false,
            }
        };
        return Some(SubagentEvent::SyncStates(sync));
    }
    if action.eq_ignore_ascii_case("model") {
        let target = args
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let (model, reasoning) = parse_subagent_model_and_reasoning(
            args.and_then(|a| a.get("model").or_else(|| a.get("Model")))
                .and_then(Value::as_str),
            extract_reasoning_field(args),
        );
        let model = model?;
        return Some(SubagentEvent::ModelChanged {
            name: target.to_owned(),
            model,
            reasoning,
        });
    }
    None
}

fn extract_reasoning_field(obj: Option<&Value>) -> Option<&str> {
    let obj = obj?;
    for key in [
        "Reasoning",
        "reasoning",
        "ReasoningEffort",
        "reasoningEffort",
        "ThoughtLevel",
        "thoughtLevel",
        "Effort",
        "effort",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn parse_known_reasoning_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "xhigh" | "extra high" | "extra_high" | "extra-high" => Some("XHigh".into()),
        "high" => Some("High".into()),
        "medium" | "med" => Some("Medium".into()),
        "low" => Some("Low".into()),
        "minimal" | "min" => Some("Minimal".into()),
        "max" => Some("Max".into()),
        "none" | "off" => Some("Off".into()),
        "thinking" | "extended" => Some("Thinking".into()),
        _ => None,
    }
}

pub(crate) fn normalize_reasoning_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("inherit")
        || trimmed.eq_ignore_ascii_case("default")
    {
        return None;
    }
    if let Some(known) = parse_known_reasoning_tag(trimmed) {
        return Some(known);
    }
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    if first.is_ascii_lowercase() && trimmed.chars().all(|c| !c.is_ascii_uppercase()) {
        let mut out = String::with_capacity(trimmed.len());
        out.push(first.to_ascii_uppercase());
        out.push_str(chars.as_str());
        Some(out)
    } else {
        Some(trimmed.to_owned())
    }
}

/// Normalize a raw subagent model identifier and optional reasoning effort into
/// concise `(model_name, reasoning_level)` display labels.
pub(crate) fn parse_subagent_model_and_reasoning(
    raw_model: Option<&str>,
    raw_reasoning: Option<&str>,
) -> (Option<String>, Option<String>) {
    let mut reasoning = raw_reasoning.and_then(normalize_reasoning_label);
    let Some(trimmed) = raw_model
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("inherit"))
    else {
        return (None, reasoning);
    };

    let mut base = trimmed;
    if let Some(no_close) = base.strip_suffix(')')
        && let Some((head, inside)) = no_close.rsplit_once('(')
        && let Some(tag) = parse_known_reasoning_tag(inside)
    {
        let head = head.trim();
        if !head.is_empty() {
            base = head;
            if reasoning.is_none() {
                reasoning = Some(tag);
            }
        }
    } else if let Some((head, tail)) = base.rsplit_once(" · ")
        && let Some(tag) = parse_known_reasoning_tag(tail)
    {
        let head = head.trim();
        if !head.is_empty() {
            base = head;
            if reasoning.is_none() {
                reasoning = Some(tag);
            }
        }
    }

    let formatted = match base {
        "flash_lite" => "Flash Lite".to_owned(),
        "flash" => "Flash".to_owned(),
        "pro" => "Pro".to_owned(),
        other => match other.strip_prefix("Gemini ") {
            Some(rest)
                if rest
                    .trim()
                    .as_bytes()
                    .first()
                    .is_some_and(|b| !b.is_ascii_digit()) =>
            {
                rest.trim().to_owned()
            }
            _ => other.trim().to_owned(),
        },
    };
    let model = (!formatted.is_empty()).then_some(formatted);
    (model, reasoning)
}

fn clean_subagent_detail(raw: &str, workspace: &Path) -> String {
    const MAX_CHARS: usize = 140;
    let ws_raw = workspace.to_string_lossy();
    let ws_clean = ws_raw.trim_end_matches(['\\', '/']);
    let strip_ws = !ws_clean.is_empty() && ws_clean != ".";

    let mut out = String::with_capacity(MAX_CHARS.min(raw.len()));
    let mut out_chars = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    let mut i = 0usize;

    while i < raw.len() {
        let rest = &raw[i..];
        if rest.starts_with('`') {
            i += 1;
            continue;
        }
        if strip_ws && let Some(consumed) = match_workspace_prefix(rest, ws_clean) {
            i += consumed;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        i += ch.len_utf8();
        if ch.is_whitespace() {
            if out_chars > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if out_chars >= MAX_CHARS {
                truncated = true;
                break;
            }
            out.push(' ');
            out_chars += 1;
            pending_space = false;
        }
        if out_chars >= MAX_CHARS {
            truncated = true;
            break;
        }
        out.push(ch);
        out_chars += 1;
    }

    if truncated {
        if let Some((last_idx, _)) = out.char_indices().next_back() {
            out.truncate(last_idx);
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
    }
    out
}

fn match_workspace_prefix(rest: &str, ws_clean: &str) -> Option<usize> {
    let rb = rest.as_bytes();
    let wb = ws_clean.as_bytes();
    if rb.len() < wb.len() || !rest.is_char_boundary(wb.len()) {
        return None;
    }
    for (&a, &b) in rb.iter().zip(wb.iter()) {
        let slash_match = matches!(a, b'/' | b'\\') && matches!(b, b'/' | b'\\');
        if !slash_match && !a.eq_ignore_ascii_case(&b) {
            return None;
        }
    }
    let mut consumed = wb.len();
    if let Some(&next) = rb.get(consumed) {
        if matches!(next, b'/' | b'\\') {
            consumed += 1;
        } else if next.is_ascii_alphanumeric() || matches!(next, b'_' | b'-') {
            return None;
        }
    }
    Some(consumed)
}

pub(crate) fn extract_subagent_conversation_id(
    update: &Value,
    output_preview: Option<&str>,
) -> Option<String> {
    if let Some(raw) = update.get("rawOutput")
        && let Some(id) = find_conversation_id_in_json(raw, 0)
    {
        return Some(id);
    }
    if let Some(meta) = update.get("_meta")
        && let Some(id) = find_conversation_id_in_json(meta, 0)
    {
        return Some(id);
    }
    output_preview.and_then(find_conversation_id_in_text)
}

fn find_conversation_id_in_json(value: &Value, depth: u8) -> Option<String> {
    const MAX_DEPTH: u8 = 8;
    if depth >= MAX_DEPTH {
        return None;
    }
    match value {
        Value::Object(map) => {
            for key in ["conversationId", "conversation_id", "subagentId"] {
                if let Some(s) = map.get(key).and_then(Value::as_str) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_owned());
                    }
                }
            }
            for nested in ["result", "data", "output", "antigravity"] {
                if let Some(v) = map.get(nested)
                    && let Some(id) = find_conversation_id_in_json(v, depth + 1)
                {
                    return Some(id);
                }
            }
            None
        }
        Value::String(s) => find_conversation_id_in_text(s),
        _ => None,
    }
}

fn find_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    find_ascii_ignore_case(haystack.as_bytes(), needle.as_bytes()).is_some()
}

pub(crate) fn find_conversation_id_in_text(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for marker in [b"conversationid".as_slice(), b"conversation_id".as_slice()] {
        let mut search_from = 0;
        while let Some(rel) = find_ascii_ignore_case(&bytes[search_from..], marker) {
            let start = search_from + rel + marker.len();
            if !text.is_char_boundary(start) {
                search_from = start;
                continue;
            }
            let trimmed = text[start..].trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\'' | '`')
            });
            let token_len = trimmed
                .as_bytes()
                .iter()
                .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                .count();
            if token_len >= 6 {
                return Some(trimmed[..token_len].to_owned());
            }
            search_from = start;
        }
    }
    // Fallback: locate a canonical UUID (8-4-4-4-12 hex).
    for word in text.split(|c: char| !(c.is_ascii_hexdigit() || c == '-')) {
        if looks_like_uuid(word) {
            return Some(word.to_owned());
        }
    }
    None
}

fn looks_like_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, byte)| matches!(i, 8 | 13 | 18 | 23) || byte.is_ascii_hexdigit())
}

fn parse_structured_subagent_list(raw: Option<&Value>) -> Option<SubagentSync> {
    let raw = raw?;
    let arr = raw
        .as_array()
        .or_else(|| raw.get("subagents").and_then(Value::as_array))
        .or_else(|| raw.get("members").and_then(Value::as_array))
        .or_else(|| raw.get("workers").and_then(Value::as_array))?;
    if arr.is_empty() {
        return Some(SubagentSync {
            updates: Vec::new(),
            none_active: true,
        });
    }
    let mut updates = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item
            .get("conversationId")
            .or_else(|| item.get("conversation_id"))
            .or_else(|| item.get("name"))
            .or_else(|| item.get("id"))
            .and_then(Value::as_str);
        let state = item
            .get("state")
            .or_else(|| item.get("status"))
            .and_then(Value::as_str)
            .and_then(parse_subagent_status_word);
        if let (Some(id), Some(st)) = (id, state) {
            updates.push((id.to_owned(), st));
        }
    }
    (!updates.is_empty()).then_some(SubagentSync {
        updates,
        none_active: false,
    })
}

fn line_indicates_none_active(text: &str) -> bool {
    contains_ascii_ignore_case(text, "no active")
        || contains_ascii_ignore_case(text, "no running")
        || contains_ascii_ignore_case(text, "no direct subagents")
        || contains_ascii_ignore_case(text, "no subagents")
        || contains_ascii_ignore_case(text, "0 active")
        || text.trim() == "[]"
}

fn is_ignored_list_token(token: &str) -> bool {
    parse_subagent_status_word(token).is_some()
        || [
            "no",
            "none",
            "status",
            "state",
            "total",
            "subagent",
            "subagents",
            "worker",
            "workers",
            "member",
            "members",
        ]
        .iter()
        .any(|kw| token.eq_ignore_ascii_case(kw))
}

pub(crate) fn parse_subagent_list_output(
    raw_output: Option<&Value>,
    output_preview: Option<&str>,
) -> SubagentSync {
    if let Some(sync) = parse_structured_subagent_list(raw_output) {
        return sync;
    }
    if raw_output.is_none()
        && let Some(text) = output_preview
    {
        let t = text.trim();
        if (t.starts_with('{') || t.starts_with('['))
            && let Ok(val) = serde_json::from_str::<Value>(t)
            && let Some(sync) = parse_structured_subagent_list(Some(&val))
        {
            return sync;
        }
    }
    let mut updates = Vec::new();
    let mut none_active = false;
    if let Some(text) = output_preview {
        if line_indicates_none_active(text) {
            none_active = true;
        }
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || line_indicates_none_active(trimmed) {
                continue;
            }
            if let Some(st) = find_status_in_line(trimmed) {
                if let Some(id) = find_conversation_id_in_text(trimmed) {
                    updates.push((id, st));
                } else if let Some(first) = trimmed
                    .trim_start_matches(['-', '*', '•', ' '])
                    .split(|c: char| c.is_whitespace() || matches!(c, ':' | '|' | '('))
                    .next()
                    .filter(|s| s.len() >= 2 && !is_ignored_list_token(s))
                {
                    updates.push((first.to_owned(), st));
                }
            }
        }
    }
    SubagentSync {
        updates,
        none_active,
    }
}

fn find_status_in_line(line: &str) -> Option<SubagentStatus> {
    for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        if let Some(st) = parse_subagent_status_word(token) {
            return Some(st);
        }
    }
    None
}

fn parse_subagent_status_word(word: &str) -> Option<SubagentStatus> {
    let w = word.trim();
    if w.len() < 4 || w.len() > 11 || !w.is_ascii() {
        return None;
    }
    let mut buf = [0u8; 11];
    for (dst, &src) in buf.iter_mut().zip(w.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    match &buf[..w.len()] {
        b"active" | b"running" | b"working" | b"in_progress" | b"in-progress" | b"pending"
        | b"starting" => Some(SubagentStatus::Active),
        b"completed" | b"done" | b"finished" | b"idle" | b"waiting" | b"succeeded" => {
            Some(SubagentStatus::Completed)
        }
        b"stopped" | b"killed" | b"terminated" | b"cancelled" | b"canceled" | b"aborted" => {
            Some(SubagentStatus::Stopped)
        }
        b"failed" | b"error" | b"errored" | b"crashed" => Some(SubagentStatus::Failed),
        _ => None,
    }
}

fn infer_tool_kind(name: &str) -> ToolCallKind {
    match name {
        "read_file" => ToolCallKind::Read,
        "edit_file" | "write_file" => ToolCallKind::Edit,
        "run_command" => ToolCallKind::Execute,
        "search_web" => ToolCallKind::Fetch,
        _ => ToolCallKind::Other,
    }
}

fn normalize_location(raw: &str, workspace: &Path) -> String {
    let trimmed = raw
        .strip_prefix("file:///")
        .or_else(|| raw.strip_prefix('/'))
        .filter(|s| s.len() >= 2 && s.as_bytes()[1] == b':')
        .unwrap_or(raw);
    let p = Path::new(trimmed);
    let ws_norm = workspace
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let cand_norm = trimmed.replace('\\', "/");
    if cand_norm.to_ascii_lowercase().starts_with(&ws_norm) {
        let rest = cand_norm[ws_norm.len()..].trim_start_matches('/');
        if !rest.is_empty() {
            return rest.to_owned();
        }
    }
    p.to_string_lossy().replace('\\', "/")
}

fn extract_locations(update: &Value, args: Option<&Value>, workspace: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = update.get("locations").and_then(Value::as_array) {
        for loc in arr {
            if let Some(path) = loc.get("path").and_then(Value::as_str) {
                let norm = normalize_location(path, workspace);
                if !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }
    if out.is_empty()
        && let Some(path) = args
            .and_then(|a| a.get("Path").or_else(|| a.get("path")))
            .and_then(Value::as_str)
    {
        out.push(normalize_location(path, workspace));
    }
    out
}

fn format_tool_title(
    name: &str,
    kind: ToolCallKind,
    raw_title: &str,
    locations: &[String],
    args: Option<&Value>,
    workspace: &Path,
) -> String {
    if name == "run_command" {
        if let Some(cmd) = args
            .and_then(|a| a.get("CommandLine").or_else(|| a.get("command")))
            .and_then(Value::as_str)
        {
            return truncate_line(cmd, 80);
        }
        if let Some(summary) = args
            .and_then(|a| a.get("toolSummary"))
            .and_then(Value::as_str)
        {
            return truncate_line(summary, 80);
        }
    }
    if name == "invoke_subagent"
        && let Some(role) = args.and_then(|a| a.get("Role")).and_then(Value::as_str)
    {
        return role.to_owned();
    }
    if name == "manage_subagents"
        && let Some(action) = args
            .and_then(|a| a.get("Action").or_else(|| a.get("action")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        if action.eq_ignore_ascii_case("kill_all") {
            return "kill all subagents".into();
        }
        if action.eq_ignore_ascii_case("kill") {
            let n = args
                .and_then(|a| {
                    a.get("ConversationIds")
                        .or_else(|| a.get("conversationIds"))
                })
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            return if n == 1 {
                "kill 1 subagent".into()
            } else if n > 1 {
                format!("kill {n} subagents")
            } else {
                "kill subagents".into()
            };
        }
        if action.eq_ignore_ascii_case("list") {
            return "list subagents".into();
        }
        return format!("{action} subagents");
    }
    if let Some(loc) = locations.first() {
        return loc.clone();
    }
    if !raw_title.is_empty() {
        let cleaned = raw_title
            .strip_prefix("File ")
            .map(|rest| normalize_location(rest, workspace))
            .unwrap_or_else(|| raw_title.to_owned());
        return truncate_line(&cleaned, 80);
    }
    if !name.is_empty() {
        return name.to_owned();
    }
    match kind {
        ToolCallKind::Read => "Read file".into(),
        ToolCallKind::Edit => "Edit file".into(),
        ToolCallKind::Execute => "Run command".into(),
        ToolCallKind::Search => "Search".into(),
        _ => "Tool call".into(),
    }
}

fn parse_subagent_update(update: &Value, workspace: &Path) -> Option<SubagentStatusUpdate> {
    let id = update
        .get("subagentSessionId")
        .or_else(|| update.get("subagentId"))
        .or_else(|| update.get("conversationId"))
        .or_else(|| update.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let role = update
        .get("title")
        .or_else(|| update.get("role"))
        .or_else(|| update.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (model, reasoning) = parse_subagent_model_and_reasoning(
        update.get("model").and_then(Value::as_str),
        extract_reasoning_field(Some(update)),
    );
    let detail = update
        .get("description")
        .or_else(|| update.get("detail"))
        .or_else(|| update.get("prompt"))
        .and_then(Value::as_str)
        .map(|s| clean_subagent_detail(s, workspace))
        .filter(|s| !s.is_empty());
    let status = update
        .get("status")
        .or_else(|| update.get("state"))
        .and_then(Value::as_str)
        .and_then(parse_subagent_status_word)
        .unwrap_or(SubagentStatus::Active);
    let output = update
        .get("output")
        .or_else(|| update.get("message"))
        .or_else(|| update.get("result"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_block(s, 4000));
    Some(SubagentStatusUpdate {
        id,
        role,
        model,
        reasoning,
        detail,
        status,
        output,
    })
}

fn extract_tool_detail(update: &Value) -> Option<String> {
    if let Some(args) = update.get("args").or_else(|| update.get("rawInput")) {
        if let Some(cmd) = args
            .get("CommandLine")
            .or_else(|| args.get("command"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(truncate_block(cmd, 800));
        }
        if let Some(path) = args
            .get("Path")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(edits) = args.get("Edits").and_then(Value::as_array) {
                return Some(format!("{path} ({} edit(s))", edits.len()));
            }
            return Some(path.to_owned());
        }
        if let Some(url) = args
            .get("url")
            .or_else(|| args.get("uri"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(url.to_owned());
        }
        if let Some(query) = args
            .get("query")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(query.to_owned());
        }
        if let Some(prompt) = args
            .get("Prompt")
            .or_else(|| args.get("prompt"))
            .or_else(|| args.get("brief"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(truncate_block(prompt, 400));
        }
        if let Some(obj) = args.as_object() {
            let mut lines = Vec::new();
            for (k, v) in obj.iter().take(4) {
                let summary = match v {
                    Value::String(s) if !s.trim().is_empty() => truncate_line(s, 90),
                    Value::Bool(b) => b.to_string(),
                    Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                lines.push(format!("{k}: {summary}"));
            }
            if !lines.is_empty() {
                return Some(truncate_block(&lines.join("\n"), 400));
            }
        }
    }
    if let Some(path) = update
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|loc| loc.get("path"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Some(path.to_owned());
    }
    None
}

fn extract_output_preview(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        if let Some(s) = raw.as_str().filter(|s| !s.trim().is_empty()) {
            return Some(truncate_block(s, 4000));
        }
        if let Some(s) = raw
            .get("output")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(truncate_block(s, 4000));
        }
        let stdout = raw
            .get("stdout")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let stderr = raw
            .get("stderr")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (stdout, stderr) {
            (Some(out), Some(err)) => {
                return Some(truncate_block(&format!("{out}\n{err}"), 4000));
            }
            (Some(out), None) => return Some(truncate_block(out, 4000)),
            (None, Some(err)) => return Some(truncate_block(err, 4000)),
            (None, None) => {}
        }
        if let Some(err) = raw
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(Value::as_str))
            })
            .or_else(|| raw.get("message").and_then(Value::as_str))
            .or_else(|| raw.get("result").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
        {
            return Some(truncate_block(err, 4000));
        }
    }
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        let mut combined = String::new();
        for item in arr {
            if let Some(t) = item
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .or_else(|| item.get("text").and_then(Value::as_str))
            {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(t);
            }
        }
        if !combined.is_empty() {
            return Some(truncate_block(&combined, 4000));
        }
    }
    None
}

fn extract_edit_stat(
    name: &str,
    kind: ToolCallKind,
    args: Option<&Value>,
    locations: &[String],
    workspace: &Path,
) -> Option<EditStat> {
    if kind != ToolCallKind::Edit && name != "edit_file" && name != "write_file" {
        return None;
    }
    let path = locations.first().cloned().or_else(|| {
        args.and_then(|a| a.get("Path").or_else(|| a.get("path")))
            .and_then(Value::as_str)
            .map(|p| normalize_location(p, workspace))
    })?;
    let mut stat = EditStat {
        path,
        added: 0,
        removed: 0,
        preview: Vec::new(),
    };
    if let Some(args) = args {
        if let Some(edits) = args.get("Edits").and_then(Value::as_array) {
            for edit in edits {
                stat.add_replacement(edit);
            }
        } else if let Some(content) = args.get("Content").and_then(Value::as_str) {
            stat.add_lines("", content);
        } else {
            stat.add_replacement(args);
        }
    }
    Some(stat)
}

impl EditStat {
    fn add_replacement(&mut self, edit: &Value) {
        let before = edit.get("Target").and_then(Value::as_str).unwrap_or("");
        let after = edit
            .get("Replacement")
            .and_then(Value::as_str)
            .unwrap_or("");
        self.add_lines(before, after);
    }

    // AGY reports replacement spans, not a workspace diff. Keep only a short
    // excerpt, excluding the unchanged context on either side of each span.
    fn add_lines(&mut self, before: &str, after: &str) {
        const MAX_LINES: usize = 24;
        let prefix = before
            .lines()
            .zip(after.lines())
            .take_while(|(a, b)| a == b)
            .count();
        let before: Vec<_> = before.lines().skip(prefix).collect();
        let after: Vec<_> = after.lines().skip(prefix).collect();
        let suffix = before
            .iter()
            .rev()
            .zip(after.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let removed = &before[..before.len() - suffix];
        let added = &after[..after.len() - suffix];
        self.removed += removed.len();
        self.added += added.len();
        let remaining = MAX_LINES - self.preview.len();
        let old_limit = remaining - added.len().min(remaining / 2);
        self.preview.extend(
            removed
                .iter()
                .take(old_limit)
                .map(|line| EditLine::Removed(truncate_block(line, 240))),
        );
        self.preview.extend(
            added
                .iter()
                .take(MAX_LINES - self.preview.len())
                .map(|line| EditLine::Added(truncate_block(line, 240))),
        );
    }
}

fn parse_test_summary(output: &str) -> Option<TestSummary> {
    let (mut passed, mut failed) = (0usize, 0usize);
    let mut matched = false;
    let mut failed_name = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("test result:") {
            let mut line_p = 0usize;
            let mut line_f = 0usize;
            for part in rest.split(';') {
                let words: Vec<&str> = part.split_whitespace().collect();
                for pair in words.windows(2) {
                    if let Ok(n) = pair[0].parse::<usize>() {
                        if pair[1].starts_with("passed") {
                            line_p = n;
                            matched = true;
                        } else if pair[1].starts_with("failed") {
                            line_f = n;
                            matched = true;
                        }
                    }
                }
            }
            passed += line_p;
            failed += line_f;
        } else if failed_name.is_none()
            && trimmed.starts_with("test ")
            && trimmed.ends_with("... FAILED")
        {
            let name = trimmed
                .trim_start_matches("test ")
                .trim_end_matches("... FAILED")
                .trim();
            if !name.is_empty() {
                failed_name = Some(name.rsplit("::").next().unwrap_or(name).to_owned());
            }
        }
    }
    matched.then_some(TestSummary {
        passed,
        failed,
        failed_name,
    })
}

fn truncate_line(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    if first.chars().count() <= max_chars {
        return first.to_owned();
    }
    let mut out: String = first.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn truncate_block(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_owned();
    out.push_str("\n… (truncated)");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_initialize_and_session_updates() {
        let init_line = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"promptCapabilities":{"image":true,"embeddedContext":true}},"agentInfo":{"name":"Antigravity ACP Server","version":"1.6.5"},"authMethods":[{"id":"oauth-personal","name":"Continue with Google","description":"Log in"}]}}"#;
        let IncomingMessage::Response {
            id: 1,
            result: Ok(res),
        } = parse_incoming_line(init_line).unwrap()
        else {
            panic!("expected response");
        };
        let info = parse_initialize_result(&res);
        assert_eq!(info.version, "1.6.5");
        assert!(info.supports_image);
        assert_eq!(info.auth_methods.len(), 1);

        let perm_line = r#"{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"c1","name":"run_command","title":"cargo test","args":{"CommandLine":"cargo test"}},"options":[{"optionId":"allow-1","name":"Allow once","kind":"allow_once"},{"optionId":"deny-1","name":"Reject","kind":"reject_once"}]}}"#;
        let IncomingMessage::ServerRequest { id, method, params } =
            parse_incoming_line(perm_line).unwrap()
        else {
            panic!("expected server request");
        };
        assert_eq!(method, "session/request_permission");
        let req = parse_permission_request(id, &params).unwrap();
        assert_eq!(req.options.len(), 2);
        assert_eq!(req.options[0].kind, PermissionOptionKind::AllowOnce);
        let reply = permission_response_json(
            &req.request_id,
            &PermissionOutcome::Selected("allow-1".into()),
        );
        assert_eq!(reply["result"]["outcome"]["outcome"], "selected");
        assert_eq!(reply["result"]["outcome"]["optionId"], "allow-1");
    }

    #[test]
    fn extracts_edit_stats_subagents_plans_and_test_summaries() {
        let ws = Path::new(r"C:\repo");
        let edit_notif = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc1",
                "name": "edit_file",
                "kind": "edit",
                "status": "completed",
                "args": {
                    "Path": r"C:\repo\src\main.rs",
                    "Target": "fn main() {\n    old();\n}",
                    "Replacement": "fn main() {\n    new_a();\n    new_b();\n}"
                }
            }
        });
        let (_, SessionUpdate::ToolCall(tc)) = parse_session_update(&edit_notif, ws).unwrap()
        else {
            panic!("expected tool call");
        };
        let stat = tc.edit_stat.unwrap();
        assert_eq!(stat.path, "src/main.rs");
        assert_eq!((stat.added, stat.removed), (2, 1));
        assert_eq!(
            stat.preview,
            [
                EditLine::Removed("    old();".into()),
                EditLine::Added("    new_a();".into()),
                EditLine::Added("    new_b();".into()),
            ]
        );

        let test_notif = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc2",
                "name": "run_command",
                "kind": "execute",
                "status": "failed",
                "args": { "CommandLine": "cargo test terminal_workspace" },
                "rawOutput": { "output": "test services::restore_active_tab ... FAILED\ntest result: FAILED. 3 passed; 1 failed; 0 ignored" }
            }
        });
        let (_, SessionUpdate::ToolCallDelta(tc2)) = parse_session_update(&test_notif, ws).unwrap()
        else {
            panic!("expected tool call update");
        };
        let summary = tc2.test_summary.unwrap();
        assert_eq!((summary.passed, summary.failed), (3, 1));
        assert_eq!(summary.failed_name.as_deref(), Some("restore_active_tab"));

        let sub_notif = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc3",
                "name": "invoke_subagent",
                "status": "in_progress",
                "args": {
                    "Role": "Test runner",
                    "TypeName": "research",
                    "Model": "Gemini Helium (High)",
                    "Prompt": "Running workspace tests for `C:\\repo\\src\\main.rs`"
                },
                "rawOutput": { "conversationId": "12345678-1234-1234-1234-123456789abc" }
            }
        });
        let (_, SessionUpdate::ToolCall(tc3)) = parse_session_update(&sub_notif, ws).unwrap()
        else {
            panic!("expected subagent tool call");
        };
        assert_eq!(
            tc3.subagent_conversation_id.as_deref(),
            Some("12345678-1234-1234-1234-123456789abc")
        );
        let Some(SubagentEvent::Spawn(spawns)) = tc3.subagent_event else {
            panic!("expected spawn event");
        };
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].role, "Test runner");
        assert_eq!(spawns[0].agent_type.as_deref(), Some("research"));
        assert_eq!(spawns[0].model.as_deref(), Some("Helium"));
        assert_eq!(spawns[0].reasoning.as_deref(), Some("High"));
        assert_eq!(spawns[0].detail, "Running workspace tests for src\\main.rs");

        let kill_notif = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc4",
                "name": "manage_subagents",
                "status": "completed",
                "args": { "Action": "kill_all" }
            }
        });
        let (_, SessionUpdate::ToolCall(tc4)) = parse_session_update(&kill_notif, ws).unwrap()
        else {
            panic!("expected manage_subagents call");
        };
        assert_eq!(tc4.title, "kill all subagents");
        assert_eq!(tc4.subagent_event, Some(SubagentEvent::StopAll));

        let swarm_models = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc5",
                "name": "swarm",
                "status": "completed",
                "args": { "action": "models" }
            }
        });
        let (_, SessionUpdate::ToolCall(tc5)) = parse_session_update(&swarm_models, ws).unwrap()
        else {
            panic!("expected swarm call");
        };
        assert!(tc5.subagent_event.is_none());
    }

    #[test]
    fn subagent_parsing_handles_edge_cases_without_corrupting_unrelated_tools() {
        // "." workspace must not strip periods, and sibling dirs must not be mangled.
        assert_eq!(
            clean_subagent_detail("Check a.rs and b.rs.", Path::new(".")),
            "Check a.rs and b.rs."
        );
        assert_eq!(
            clean_subagent_detail(
                "Compare `c:/repo/src/lib.rs` with `C:\\repo-other\\src\\lib.rs`",
                Path::new(r"C:\repo"),
            ),
            "Compare src/lib.rs with C:\\repo-other\\src\\lib.rs"
        );

        // Swarm `n` is clamped so malformed counts cannot blow up memory.
        let huge_swarm = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-huge",
                "name": "swarm",
                "status": "in_progress",
                "args": { "action": "add", "name": "worker", "n": 1_000_000 }
            }
        });
        let (_, SessionUpdate::ToolCall(tc_huge)) =
            parse_session_update(&huge_swarm, Path::new(r"C:\repo")).unwrap()
        else {
            panic!("expected swarm call");
        };
        let Some(SubagentEvent::Spawn(spawns)) = tc_huge.subagent_event else {
            panic!("expected spawn");
        };
        assert_eq!(spawns.len(), MAX_SWARM_SPAWNS);
        assert!(spawns.iter().all(|s| s.conversation_id.is_none()));

        // "No active subagents" must not create a bogus ("No", Active) update.
        let empty_list = parse_subagent_list_output(None, Some("No active subagents"));
        assert!(empty_list.none_active);
        assert!(empty_list.updates.is_empty());

        // Unrelated edit_file rawOutput object must not leak raw JSON into output_preview
        // or extract a bogus conversationId.
        let edit = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-edit",
                "name": "edit_file",
                "status": "completed",
                "args": { "Path": r"C:\repo\a.rs", "Target": "old", "Replacement": "new" },
                "rawOutput": { "applied": true, "uuid": "12345678-1234-1234-1234-123456789abc" }
            }
        });
        let (_, SessionUpdate::ToolCallDelta(tc_edit)) =
            parse_session_update(&edit, Path::new(r"C:\repo")).unwrap()
        else {
            panic!("expected edit delta");
        };
        assert!(tc_edit.output_preview.is_none());
        assert!(tc_edit.subagent_conversation_id.is_none());

        // Nameless completed delta with structured rawOutput populates subagent_sync directly.
        let list_delta = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-list",
                "status": "completed",
                "rawOutput": { "subagents": [{ "conversationId": "conv-123456", "state": "done" }] }
            }
        });
        let (_, SessionUpdate::ToolCallDelta(tc_list)) =
            parse_session_update(&list_delta, Path::new(r"C:\repo")).unwrap()
        else {
            panic!("expected list delta");
        };
        assert!(tc_list.output_preview.is_none());
        assert_eq!(
            tc_list.subagent_sync,
            Some(SubagentSync {
                updates: vec![("conv-123456".into(), SubagentStatus::Completed)],
                none_active: false,
            })
        );
    }

    #[test]
    fn parses_plan_updates_subagent_updates_commentary_phase_and_rich_details() {
        let ws = Path::new(r"C:\repo");

        let plan_notif = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "plan_update",
                "explanation": "Auditing AGY ACP handlers",
                "entries": [
                    { "content": "Add elicitation", "status": "in_progress" },
                    { "content": "Add tests", "status": "pending" }
                ]
            }
        });
        let (
            _,
            SessionUpdate::Plan {
                explanation,
                entries,
            },
        ) = parse_session_update(&plan_notif, ws).unwrap()
        else {
            panic!("expected plan update");
        };
        assert_eq!(explanation.as_deref(), Some("Auditing AGY ACP handlers"));
        assert_eq!(entries.len(), 2);

        let commentary = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "phase": "commentary",
                "content": { "type": "text", "text": "Checking files..." }
            }
        });
        assert_eq!(
            parse_session_update(&commentary, ws),
            Some((
                "s1".into(),
                SessionUpdate::AgentProgressChunk("Checking files...".into())
            ))
        );

        let sub_upd = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "subagent_update",
                "subagentSessionId": "sub-99",
                "title": "Code Reviewer",
                "status": "completed",
                "output": "No regressions found."
            }
        });
        let (_, SessionUpdate::SubagentUpdate(upd)) = parse_session_update(&sub_upd, ws).unwrap()
        else {
            panic!("expected subagent update");
        };
        assert_eq!(upd.id, "sub-99");
        assert_eq!(upd.status, SubagentStatus::Completed);
        assert_eq!(upd.output.as_deref(), Some("No regressions found."));

        // Model + reasoning normalization covers embedded tags, separate fields, and non-reasoning parens.
        assert_eq!(
            parse_subagent_model_and_reasoning(Some("Gemini Neon (High)"), None),
            (Some("Neon".into()), Some("High".into()))
        );
        assert_eq!(
            parse_subagent_model_and_reasoning(Some("Gemini 3.1 Pro"), Some("extra_high")),
            (Some("Gemini 3.1 Pro".into()), Some("XHigh".into()))
        );
        assert_eq!(
            parse_subagent_model_and_reasoning(Some("Claude Opus 4.6 (Thinking)"), Some("high")),
            (Some("Claude Opus 4.6".into()), Some("High".into()))
        );
        assert_eq!(
            parse_subagent_model_and_reasoning(Some("Orchestrator (Neon)"), None),
            (Some("Orchestrator (Neon)".into()), None)
        );
        assert_eq!(
            parse_subagent_model_and_reasoning(Some("inherit"), None),
            (None, None)
        );
        assert_eq!(
            parse_subagent_model_and_reasoning(Some("gpt-5.4"), Some("medium")),
            (Some("gpt-5.4".into()), Some("Medium".into()))
        );

        let mcp_perm = json!({
            "sessionId": "s1",
            "toolCall": {
                "toolCallId": "p1",
                "name": "mcp_fetch",
                "title": "Fetch docs",
                "rawInput": { "url": "https://example.com/docs" }
            },
            "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }]
        });
        let req = parse_permission_request(json!(5), &mcp_perm).unwrap();
        assert_eq!(req.detail.as_deref(), Some("https://example.com/docs"));
    }
}
