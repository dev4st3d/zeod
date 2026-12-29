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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolCallUpdate {
    pub(crate) tool_call_id: String,
    pub(crate) name: String,
    pub(crate) kind: ToolCallKind,
    pub(crate) title: String,
    pub(crate) status: ToolCallStatus,
    pub(crate) locations: Vec<String>,
    pub(crate) output_preview: Option<String>,
    pub(crate) is_subagent: bool,
    pub(crate) subagent_role: Option<String>,
    pub(crate) subagent_detail: Option<String>,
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
    pub(crate) title: String,
    pub(crate) detail: Option<String>,
    pub(crate) options: Vec<PermissionOption>,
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
pub(crate) enum SessionUpdate {
    UserMessageChunk(String),
    AgentThoughtChunk(String),
    AgentMessageChunk(String),
    ToolCall(ToolCallUpdate),
    ToolCallDelta(ToolCallUpdate),
    Plan(Vec<PlanEntry>),
    AvailableCommands(Vec<SlashCommandInfo>),
    ConfigOptions(Vec<ConfigOption>),
    CurrentMode(String),
    SessionInfo { title: Option<String> },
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
        title,
        detail,
        options,
    })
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
            SessionUpdate::AgentMessageChunk(text)
        }
        "tool_call" => SessionUpdate::ToolCall(parse_tool_call(update, workspace)?),
        "tool_call_update" => SessionUpdate::ToolCallDelta(parse_tool_call(update, workspace)?),
        "plan" => {
            let entries = update
                .get("entries")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            let content = e.get("content")?.as_str()?.trim().to_owned();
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
            SessionUpdate::Plan(entries)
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
    let output_preview = extract_output_preview(update);
    let is_subagent = name == "invoke_subagent" || name == "swarm";
    let (subagent_role, subagent_detail) = if is_subagent {
        let role = args
            .and_then(|a| {
                a.get("Role")
                    .or_else(|| a.get("role"))
                    .or_else(|| a.get("name"))
                    .or_else(|| a.get("TypeName"))
            })
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| "Subagent".to_owned());
        let prompt = args
            .and_then(|a| {
                a.get("Prompt")
                    .or_else(|| a.get("prompt"))
                    .or_else(|| a.get("brief"))
            })
            .and_then(Value::as_str)
            .map(|p| truncate_line(p, 84));
        (Some(role), prompt)
    } else {
        (None, None)
    };
    let plan_steps = if name == "update_steps" {
        args.and_then(|a| a.get("steps"))
            .and_then(Value::as_array)
            .map(|steps| {
                steps
                    .iter()
                    .filter_map(|s| {
                        let content = s.get("title")?.as_str()?.trim().to_owned();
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
                    .collect()
            })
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
        is_subagent,
        subagent_role,
        subagent_detail,
        plan_steps,
        edit_stat,
        test_summary,
    })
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

fn extract_tool_detail(update: &Value) -> Option<String> {
    let args = update.get("args").or_else(|| update.get("rawInput"))?;
    if let Some(cmd) = args
        .get("CommandLine")
        .or_else(|| args.get("command"))
        .and_then(Value::as_str)
    {
        return Some(cmd.to_owned());
    }
    if let Some(path) = args
        .get("Path")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
    {
        return Some(path.to_owned());
    }
    if let Some(query) = args.get("query").and_then(Value::as_str) {
        return Some(query.to_owned());
    }
    None
}

fn extract_output_preview(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        if let Some(s) = raw.as_str() {
            return Some(truncate_block(s, 4000));
        }
        if let Some(s) = raw.get("output").and_then(Value::as_str) {
            return Some(truncate_block(s, 4000));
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
                "args": { "Role": "Test runner", "Prompt": "Running workspace tests" }
            }
        });
        let (_, SessionUpdate::ToolCall(tc3)) = parse_session_update(&sub_notif, ws).unwrap()
        else {
            panic!("expected subagent tool call");
        };
        assert!(tc3.is_subagent);
        assert_eq!(tc3.subagent_role.as_deref(), Some("Test runner"));
    }
}
