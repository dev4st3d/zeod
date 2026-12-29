//! Pure UI state and presentation helpers for the Antigravity pane.

use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::services::agy::{
    context::{ContextAttachment, FileCandidate},
    protocol::{
        AgentInfo, ConfigOption, EditStat, PermissionRequest, PlanEntry, PlanStatus,
        SessionSummary, SlashCommandInfo, TestSummary, ToolCallKind, ToolCallStatus,
        ToolCallUpdate, UsageInfo,
    },
    settings::AgySettings,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionState {
    Connecting,
    Ready,
    AuthRequired(String),
    Disconnected(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TurnStatus {
    Working,
    NeedsApproval,
    Completed,
    Paused,
    Failed(String),
}

#[derive(Clone, Debug)]
pub(crate) struct ToolCallEntry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: ToolCallKind,
    pub(crate) title: String,
    pub(crate) status: ToolCallStatus,
    pub(crate) locations: Vec<String>,
    pub(super) edit: Option<EditStat>,
    pub(crate) output_preview: Option<String>,
    pub(crate) started_at: Instant,
    pub(crate) duration_secs: Option<u64>,
    pub(crate) test_summary: Option<TestSummary>,
}

impl ToolCallEntry {
    pub(crate) fn verb(&self) -> &'static str {
        let running = matches!(
            self.status,
            ToolCallStatus::Pending | ToolCallStatus::InProgress
        );
        match self.kind {
            ToolCallKind::Read => {
                if running {
                    "Reading"
                } else {
                    "Read"
                }
            }
            ToolCallKind::Edit => {
                if running {
                    "Editing"
                } else {
                    "Edited"
                }
            }
            ToolCallKind::Delete => {
                if running {
                    "Deleting"
                } else {
                    "Deleted"
                }
            }
            ToolCallKind::Move => {
                if running {
                    "Moving"
                } else {
                    "Moved"
                }
            }
            ToolCallKind::Search => {
                if running {
                    "Searching"
                } else {
                    "Searched"
                }
            }
            ToolCallKind::Execute => {
                if running {
                    "Running"
                } else {
                    "Ran"
                }
            }
            ToolCallKind::Fetch => {
                if running {
                    "Fetching"
                } else {
                    "Fetched"
                }
            }
            ToolCallKind::Think => "Thought",
            ToolCallKind::Other => {
                if self.name == "invoke_subagent" {
                    "Subagent"
                } else if running {
                    "Running"
                } else {
                    "Ran"
                }
            }
        }
    }

    pub(crate) fn elapsed_secs(&self) -> u64 {
        self.duration_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SubagentEntry {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) detail: String,
    pub(crate) status: ToolCallStatus,
    pub(crate) started_at: Instant,
    pub(crate) duration_secs: Option<u64>,
}

impl SubagentEntry {
    pub(crate) fn elapsed_secs(&self) -> u64 {
        self.duration_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs())
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.status,
            ToolCallStatus::Pending | ToolCallStatus::InProgress
        )
    }
}

#[derive(Clone, Debug)]
pub(super) enum Activity {
    Thought(String),
    // Tool entries are append-only. Subsequent ACP deltas update the same row in place.
    Tool(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct ConversationTurn {
    pub(crate) id: u64,
    pub(crate) user_text: String,
    pub(super) attachments: Vec<ContextAttachment>,
    pub(crate) assistant_text: String,
    pub(super) activity: Vec<Activity>,
    pub(crate) status: TurnStatus,
    pub(crate) started_at: Instant,
    pub(crate) elapsed_secs: Option<u64>,
    pub(crate) tool_calls: Vec<ToolCallEntry>,
    pub(super) activity_expanded: bool,
    pub(crate) expanded_tool_ids: HashSet<String>,
}

impl ConversationTurn {
    pub(crate) fn new(id: u64, user_text: String, attachments: Vec<ContextAttachment>) -> Self {
        Self {
            id,
            user_text,
            attachments,
            assistant_text: String::new(),
            activity: Vec::new(),
            status: TurnStatus::Working,
            started_at: Instant::now(),
            elapsed_secs: None,
            tool_calls: Vec::new(),
            activity_expanded: false,
            expanded_tool_ids: HashSet::new(),
        }
    }

    pub(crate) fn elapsed_secs(&self) -> u64 {
        self.elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs())
    }

    pub(super) fn append_thought(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        match self.activity.last_mut() {
            Some(Activity::Thought(text)) => text.push_str(chunk),
            _ => self.activity.push(Activity::Thought(chunk.to_owned())),
        }
    }

    pub(crate) fn upsert_tool(&mut self, update: &ToolCallUpdate) {
        // A tool can repeat its input on completion, or finish with status alone.
        // Keep a single edit on the tool in place.
        let finished = matches!(
            update.status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        );
        if let Some(existing) = self
            .tool_calls
            .iter_mut()
            .find(|t| t.id == update.tool_call_id)
        {
            if !update.name.is_empty() {
                existing.name = update.name.clone();
            }
            // Status-only updates carry the protocol's fallback title and kind.
            if !update.title.is_empty() && update.title != "Tool call" {
                existing.title = update.title.clone();
            }
            if update.kind != ToolCallKind::Other {
                existing.kind = update.kind;
            }
            existing.status = update.status;
            if !update.locations.is_empty() {
                existing.locations = update.locations.clone();
            }
            if let Some(edit) = &update.edit_stat
                && (existing.edit.is_none() || !edit.preview.is_empty())
            {
                existing.edit = Some(edit.clone());
            }
            if update.output_preview.is_some() {
                existing.output_preview = update.output_preview.clone();
            }
            if update.test_summary.is_some() {
                existing.test_summary = update.test_summary.clone();
            }
            if finished && existing.duration_secs.is_none() {
                existing.duration_secs = Some(existing.started_at.elapsed().as_secs().max(1));
            }
            return;
        }
        self.activity.push(Activity::Tool(self.tool_calls.len()));
        self.tool_calls.push(ToolCallEntry {
            id: update.tool_call_id.clone(),
            name: update.name.clone(),
            kind: update.kind,
            title: update.title.clone(),
            status: update.status,
            locations: update.locations.clone(),
            edit: update.edit_stat.clone(),
            output_preview: update.output_preview.clone(),
            started_at: Instant::now(),
            duration_secs: finished.then_some(1),
            test_summary: update.test_summary.clone(),
        });
    }
}

#[derive(Clone, Debug)]
pub(crate) struct QueuedPrompt {
    pub(crate) text: String,
    pub(crate) attachments: Vec<ContextAttachment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RightPopover {
    Tasks,
    Subagents,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComposerMenu {
    AddContext,
    Mode,
    Model,
    Effort,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuleBucket {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableSortDir {
    Asc,
    Desc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableSort {
    pub(crate) col: usize,
    pub(crate) dir: TableSortDir,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CopyTarget {
    Turn(u64),
    CodeBlock(u64, usize),
    TableMarkdown(u64, usize),
    TableCsv(u64, usize),
}

#[derive(Clone, Debug)]
pub(crate) enum AutocompleteState {
    Files {
        trigger_start: usize,
        results: Vec<FileCandidate>,
        selected: usize,
        loading: bool,
    },
    Commands {
        query: String,
        selected: usize,
    },
}

pub(crate) struct AgyState {
    pub(crate) connection: ConnectionState,
    pub(crate) agent_info: AgentInfo,
    pub(crate) session_id: Option<String>,
    pub(crate) session_title: Option<String>,
    pub(crate) viewing_history: bool,
    pub(crate) show_all_conversations: bool,
    pub(crate) search_open: bool,
    pub(crate) search_query: String,
    pub(crate) project_sessions: Vec<SessionSummary>,
    pub(crate) all_sessions: Vec<SessionSummary>,
    pub(crate) loading_sessions: bool,
    pub(crate) loading_conversation: bool,
    pub(crate) turns: Vec<ConversationTurn>,
    pub(crate) next_turn_id: u64,
    pub(crate) active_turn_id: Option<u64>,
    pub(crate) queued: Vec<QueuedPrompt>,
    pub(crate) pending_permissions: Vec<PermissionRequest>,
    pub(crate) plan: Vec<PlanEntry>,
    pub(crate) subagents: Vec<SubagentEntry>,
    pub(crate) config_options: Vec<ConfigOption>,
    pub(crate) current_mode: String,
    pub(crate) commands: Vec<SlashCommandInfo>,
    pub(crate) usage: UsageInfo,
    pub(crate) attachments: Vec<ContextAttachment>,
    pub(crate) paste_counter: usize,
    pub(crate) autocomplete: Option<AutocompleteState>,
    pub(crate) composer_menu: Option<ComposerMenu>,
    pub(crate) popover: Option<RightPopover>,
    pub(crate) settings: AgySettings,
    pub(crate) settings_notice: Option<String>,
    pub(super) settings_permissions: bool,
    pub(crate) settings_rule_bucket: RuleBucket,
    pub(crate) banner_notice: Option<String>,
    pub(crate) composer_has_text: bool,
    pub(crate) suppress_autocomplete_once: bool,
    pub(crate) table_sorts: HashMap<(u64, usize), TableSort>,
    pub(crate) active_copy: Option<CopyTarget>,
    pub(crate) copy_gen: u64,
}

impl Default for AgyState {
    fn default() -> Self {
        Self {
            connection: ConnectionState::Connecting,
            agent_info: AgentInfo::default(),
            session_id: None,
            session_title: None,
            viewing_history: true,
            show_all_conversations: false,
            search_open: false,
            search_query: String::new(),
            project_sessions: Vec::new(),
            all_sessions: Vec::new(),
            loading_sessions: true,
            loading_conversation: false,
            turns: Vec::new(),
            next_turn_id: 1,
            active_turn_id: None,
            queued: Vec::new(),
            pending_permissions: Vec::new(),
            plan: Vec::new(),
            subagents: Vec::new(),
            config_options: Vec::new(),
            current_mode: "auto".into(),
            commands: default_local_commands(),
            usage: UsageInfo::default(),
            attachments: Vec::new(),
            paste_counter: 0,
            autocomplete: None,
            composer_menu: None,
            popover: None,
            settings: AgySettings::default(),
            settings_notice: None,
            settings_permissions: false,
            settings_rule_bucket: RuleBucket::Allow,
            banner_notice: None,
            composer_has_text: false,
            suppress_autocomplete_once: false,
            table_sorts: HashMap::new(),
            active_copy: None,
            copy_gen: 0,
        }
    }
}

impl AgyState {
    pub(crate) fn is_working(&self) -> bool {
        self.active_turn_id.is_some()
    }

    pub(crate) fn needs_attention(&self) -> bool {
        !self.pending_permissions.is_empty()
    }

    pub(crate) fn tab_title(&self) -> String {
        if let Some(title) = self
            .session_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
        {
            return title.to_owned();
        }
        if let Some(first) = self.turns.first() {
            let trimmed = first.user_text.trim();
            if !trimmed.is_empty() {
                let mut short: String = trimmed.chars().take(36).collect();
                if trimmed.chars().count() > 36 {
                    short.push('…');
                }
                return short;
            }
        }
        "Antigravity".to_owned()
    }

    pub(crate) fn config_option(&self, id: &str) -> Option<&ConfigOption> {
        self.config_options
            .iter()
            .find(|o| o.id == id || o.category == id)
    }

    pub(crate) fn mode_label(&self) -> String {
        if let Some(opt) = self.config_option("mode")
            && let Some(choice) = opt.options.iter().find(|c| c.value == opt.current_value)
        {
            return choice.name.clone();
        }
        match self.current_mode.as_str() {
            "accept-edits" => "Accept edits".into(),
            "auto" => "Auto".into(),
            "plan" => "Plan".into(),
            _ => "Default".into(),
        }
    }

    pub(crate) fn model_label(&self) -> String {
        if let Some(opt) = self.config_option("model")
            && let Some(choice) = opt.options.iter().find(|c| c.value == opt.current_value)
        {
            return choice.name.clone();
        }
        "Default model".into()
    }

    pub(crate) fn effort_label(&self) -> String {
        if let Some(opt) = self.config_option("thought_level")
            && let Some(choice) = opt.options.iter().find(|c| c.value == opt.current_value)
        {
            return choice.name.clone();
        }
        "High".into()
    }

    pub(crate) fn cycle_table_sort(&mut self, turn_id: u64, offset: usize, col: usize) {
        let key = (turn_id, offset);
        let next = match self.table_sorts.get(&key).copied() {
            Some(TableSort {
                col: c,
                dir: TableSortDir::Asc,
            }) if c == col => Some(TableSort {
                col,
                dir: TableSortDir::Desc,
            }),
            Some(TableSort {
                col: c,
                dir: TableSortDir::Desc,
            }) if c == col => None,
            _ => Some(TableSort {
                col,
                dir: TableSortDir::Asc,
            }),
        };
        if let Some(sort) = next {
            self.table_sorts.insert(key, sort);
        } else {
            self.table_sorts.remove(&key);
        }
    }

    pub(crate) fn plan_counts(&self) -> (usize, usize, usize) {
        let total = self.plan.len();
        let done = self
            .plan
            .iter()
            .filter(|e| e.status == PlanStatus::Completed)
            .count();
        let in_progress = self
            .plan
            .iter()
            .filter(|e| e.status == PlanStatus::InProgress)
            .count();
        (done, total, in_progress)
    }

    pub(crate) fn running_subagent_count(&self) -> usize {
        self.subagents.iter().filter(|s| s.is_running()).count()
    }

    pub(crate) fn upsert_subagent(&mut self, update: &ToolCallUpdate) {
        let finished = matches!(
            update.status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        );
        if let Some(existing) = self
            .subagents
            .iter_mut()
            .find(|s| s.id == update.tool_call_id)
        {
            existing.status = update.status;
            if let Some(role) = &update.subagent_role {
                existing.role = role.clone();
            }
            if let Some(detail) = &update.subagent_detail {
                existing.detail = detail.clone();
            }
            if finished && existing.duration_secs.is_none() {
                existing.duration_secs = Some(existing.started_at.elapsed().as_secs().max(1));
            }
            return;
        }
        self.subagents.push(SubagentEntry {
            id: update.tool_call_id.clone(),
            role: update
                .subagent_role
                .clone()
                .unwrap_or_else(|| "Subagent".into()),
            detail: update
                .subagent_detail
                .clone()
                .unwrap_or_else(|| update.title.clone()),
            status: update.status,
            started_at: Instant::now(),
            duration_secs: finished.then_some(1),
        });
    }

    pub(crate) fn filtered_commands(&self, query: &str) -> Vec<&SlashCommandInfo> {
        let q = query.trim().to_ascii_lowercase();
        self.commands
            .iter()
            .filter(|c| {
                q.is_empty()
                    || c.name.to_ascii_lowercase().contains(&q)
                    || c.description.to_ascii_lowercase().contains(&q)
            })
            .take(8)
            .collect()
    }

    pub(crate) fn visible_sessions(&self) -> Vec<&SessionSummary> {
        let source = if self.show_all_conversations {
            &self.all_sessions
        } else {
            &self.project_sessions
        };
        let q = self.search_query.trim().to_ascii_lowercase();
        source
            .iter()
            .filter(|s| {
                q.is_empty()
                    || s.title.to_ascii_lowercase().contains(&q)
                    || s.cwd.to_ascii_lowercase().contains(&q)
            })
            .collect()
    }

    pub(crate) fn merge_commands(&mut self, remote: Vec<SlashCommandInfo>) {
        let mut combined = default_local_commands();
        for cmd in remote {
            if !combined.iter().any(|c| c.name == cmd.name) {
                combined.push(cmd);
            }
        }
        self.commands = combined;
    }

    pub(crate) fn reset_conversation(&mut self) {
        self.turns.clear();
        self.active_turn_id = None;
        self.queued.clear();
        self.pending_permissions.clear();
        self.plan.clear();
        self.subagents.clear();
        self.session_title = None;
        self.usage = UsageInfo::default();
        self.composer_menu = None;
        self.autocomplete = None;
        self.popover = None;
        self.table_sorts.clear();
        self.active_copy = None;
    }
}

pub(crate) fn default_local_commands() -> Vec<SlashCommandInfo> {
    vec![
        SlashCommandInfo {
            name: "new".into(),
            description: "Start a fresh Antigravity conversation in this project.".into(),
        },
        SlashCommandInfo {
            name: "history".into(),
            description: "Browse and search recent conversations.".into(),
        },
        SlashCommandInfo {
            name: "permissions".into(),
            description: "Manage execution mode, sandbox, and allow/ask/deny rules.".into(),
        },
        SlashCommandInfo {
            name: "settings".into(),
            description: "Open Antigravity CLI settings and account status.".into(),
        },
    ]
}

/// Detect an active `@file` or `/command` trigger at the end of the composer input.
pub(crate) fn detect_autocomplete_trigger(text: &str) -> Option<(char, usize, String)> {
    let trimmed_end = text;
    if trimmed_end.is_empty() {
        return None;
    }
    let bytes = trimmed_end.as_bytes();
    let mut i = bytes.len();
    while i > 0 {
        let b = bytes[i - 1];
        if b.is_ascii_whitespace() {
            return None;
        }
        if b == b'@' || b == b'/' {
            let start = i - 1;
            let valid_boundary = start == 0 || bytes[start - 1].is_ascii_whitespace();
            if valid_boundary {
                // Only trigger `/` at the very beginning of the prompt.
                if b == b'/' && start != 0 {
                    return None;
                }
                let query = &trimmed_end[start + 1..];
                return Some((b as char, start, query.to_owned()));
            }
            return None;
        }
        i -= 1;
    }
    None
}

pub(crate) fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

pub(crate) fn format_tokens(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{}k", count / 1_000)
    } else {
        count.to_string()
    }
}

/// Format an RFC 3339 UTC timestamp (e.g. `2026-12-29T04:55:03Z`) as a concise relative label.
pub(crate) fn format_relative_time(iso: &str) -> String {
    let Some(ts) = parse_rfc3339_utc(iso) else {
        return String::new();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(ts);
    let diff = now.saturating_sub(ts);
    if diff < 60 {
        "Just now".into()
    } else if diff < 3600 {
        format!("{} min ago", diff / 60)
    } else if diff < 86_400 {
        let hrs = diff / 3600;
        if hrs == 1 {
            "1 hr ago".into()
        } else {
            format!("{hrs} hr ago")
        }
    } else if diff < 172_800 {
        "Yesterday".into()
    } else if let Some((_, month, day)) = parse_ymd(iso) {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let m = MONTHS.get(month.saturating_sub(1) as usize).unwrap_or(&"");
        format!("{m} {day}")
    } else {
        String::new()
    }
}

fn parse_ymd(iso: &str) -> Option<(i32, u32, u32)> {
    let date = iso.split('T').next()?;
    let mut parts = date.split('-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    (1..=12).contains(&m).then_some(())?;
    (1..=31).contains(&d).then_some(())?;
    Some((y, m, d))
}

fn parse_rfc3339_utc(iso: &str) -> Option<i64> {
    let (y, m, d) = parse_ymd(iso)?;
    let time_part = iso.split('T').nth(1)?;
    let hms = time_part
        .trim_end_matches('Z')
        .split(['.', '+', '-'])
        .next()?;
    let mut parts = hms.split(':');
    let hh: i64 = parts.next()?.parse().ok()?;
    let mm: i64 = parts.next()?.parse().ok()?;
    let ss: i64 = parts.next()?.parse().ok()?;
    let days = days_from_civil(y, m, d);
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Howard Hinnant's civil-from-epoch day count algorithm.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_deltas_keep_the_original_order_between_thoughts() {
        use crate::services::agy::protocol::{SessionUpdate, parse_session_update};
        let mut turn = ConversationTurn::new(1, String::new(), vec![]);
        let apply = |turn: &mut ConversationTurn, update| {
            let params = serde_json::json!({"sessionId": "test", "update": update});
            let (_, event) = parse_session_update(&params, std::path::Path::new(".")).unwrap();
            match event {
                SessionUpdate::ToolCall(tool) | SessionUpdate::ToolCallDelta(tool) => {
                    turn.upsert_tool(&tool);
                }
                _ => unreachable!(),
            }
        };
        turn.append_thought("Read ");
        turn.append_thought("first.");
        apply(
            &mut turn,
            serde_json::json!({
                "sessionUpdate":"tool_call", "toolCallId":"a", "title":"main.rs", "kind":"read"
            }),
        );
        turn.append_thought("Now test.");
        apply(
            &mut turn,
            serde_json::json!({
                "sessionUpdate":"tool_call", "toolCallId":"b", "title":"cargo test", "kind":"execute"
            }),
        );
        apply(
            &mut turn,
            serde_json::json!({
                "sessionUpdate":"tool_call_update", "toolCallId":"a", "status":"completed"
            }),
        );
        assert!(matches!(
            turn.activity.as_slice(),
            [Activity::Thought(a), Activity::Tool(0), Activity::Thought(b), Activity::Tool(1)]
                if a == "Read first." && b == "Now test."
        ));
        assert_eq!(turn.tool_calls.len(), 2);
        assert_eq!(turn.tool_calls[0].title, "main.rs");
        assert_eq!(turn.tool_calls[0].kind, ToolCallKind::Read);
        assert_eq!(turn.tool_calls[0].status, ToolCallStatus::Completed);
    }

    #[test]
    fn completed_edits_ignore_repeated_inputs_and_failed_tools() {
        use crate::services::agy::protocol::{SessionUpdate, parse_session_update};
        let mut turn = ConversationTurn::new(1, String::new(), vec![]);
        for (id, status, has_input, count) in [
            ("a", "in_progress", true, 0),
            ("a", "completed", true, 1),
            ("a", "completed", false, 1),
            ("b", "failed", true, 1),
            ("c", "in_progress", true, 1),
            ("c", "completed", false, 2),
        ] {
            let mut event = serde_json::json!({
                "sessionUpdate":"tool_call_update", "toolCallId":id, "status":status,
            });
            if has_input {
                event["name"] = "edit_file".into();
                event["args"] = serde_json::json!({"Path":"a.rs", "Target":"a", "Replacement":"b"});
            }
            let params = serde_json::json!({"sessionId":"s", "update":event});
            let (_, SessionUpdate::ToolCallDelta(tool)) =
                parse_session_update(&params, std::path::Path::new(".")).unwrap()
            else {
                panic!("expected tool update")
            };
            turn.upsert_tool(&tool);
            let completed_edits: Vec<_> = turn
                .tool_calls
                .iter()
                .filter(|t| t.status == ToolCallStatus::Completed)
                .filter_map(|t| t.edit.as_ref())
                .collect();
            assert_eq!(completed_edits.len(), count);
            assert_eq!(
                completed_edits.iter().map(|edit| edit.added).sum::<usize>(),
                count
            );
        }
    }

    #[test]
    fn detects_at_and_slash_triggers() {
        assert_eq!(
            detect_autocomplete_trigger("Restore the active tab @term"),
            Some(('@', 23, "term".into()))
        );
        assert_eq!(detect_autocomplete_trigger("@"), Some(('@', 0, "".into())));
        assert_eq!(
            detect_autocomplete_trigger("/pl"),
            Some(('/', 0, "pl".into()))
        );
        assert_eq!(detect_autocomplete_trigger("path/to/file"), None);
        assert_eq!(detect_autocomplete_trigger("email@example.com"), None);
        assert_eq!(detect_autocomplete_trigger("@term "), None);
    }

    #[test]
    fn formats_durations_tokens_and_rfc3339() {
        assert_eq!(format_duration(12), "12s");
        assert_eq!(format_duration(74), "1m 14s");
        assert_eq!(format_tokens(17_210), "17k");
        assert_eq!(format_tokens(1_048_576), "1.0M");
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert!(parse_rfc3339_utc("2026-12-23T10:00:00Z").is_some());
    }
}
