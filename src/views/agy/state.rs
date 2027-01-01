//! Pure UI state and presentation helpers for the Antigravity pane.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::services::agy::{
    context::{ContextAttachment, FileCandidate},
    protocol::{
        AgentInfo, ConfigOption, EditStat, PermissionRequest, PlanEntry, PlanStatus,
        SessionSummary, SlashCommandInfo, SubagentEvent, SubagentSpawn, SubagentStatus,
        SubagentStatusUpdate, SubagentSync, TestSummary, ToolCallKind, ToolCallStatus,
        ToolCallUpdate, UsageInfo, parse_subagent_list_output, parse_subagent_model_and_reasoning,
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
    NeedsInput,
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
                    if running { "Launching" } else { "Launched" }
                } else if self.name == "manage_subagents" {
                    if running { "Managing" } else { "Managed" }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SubagentCounts {
    pub(crate) active: usize,
    pub(crate) failed: usize,
    pub(crate) completed: usize,
    pub(crate) stopped: usize,
    pub(crate) total: usize,
}

impl SubagentCounts {
    pub(crate) fn summary_text(self) -> String {
        if self.total == 0 {
            return "No subagents launched".into();
        }
        let mut out = String::with_capacity(48);
        let _ = write!(out, "{} active", self.active);
        self.write_inactive_parts(&mut out, true);
        out
    }

    pub(crate) fn inactive_summary(self) -> Option<String> {
        if self.failed == 0 && self.completed == 0 && self.stopped == 0 {
            return None;
        }
        let mut out = String::with_capacity(36);
        self.write_inactive_parts(&mut out, false);
        Some(out)
    }

    fn write_inactive_parts(self, out: &mut String, mut has_prev: bool) {
        for (count, label) in [
            (self.failed, "failed"),
            (self.completed, "done"),
            (self.stopped, "stopped"),
        ] {
            if count > 0 {
                if has_prev {
                    out.push_str(" · ");
                }
                let _ = write!(out, "{count} {label}");
                has_prev = true;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SubagentEntry {
    pub(crate) id: String,
    pub(crate) launch_tool_call_id: String,
    pub(crate) conversation_id: Option<String>,
    pub(crate) role: String,
    pub(crate) agent_type: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
    pub(crate) detail: String,
    pub(crate) output: Option<String>,
    pub(crate) status: SubagentStatus,
    pub(crate) started_at: Instant,
    pub(crate) duration_secs: Option<u64>,
    pub(crate) replayed: bool,
    pub(crate) created_seq: u64,
    pub(crate) updated_seq: u64,
}

impl SubagentEntry {
    pub(crate) fn is_active(&self) -> bool {
        self.status == SubagentStatus::Active
    }

    pub(crate) fn display_duration(&self) -> Option<String> {
        if self.is_active() {
            return Some(format_duration(self.started_at.elapsed().as_secs()));
        }
        if self.replayed {
            return None;
        }
        self.duration_secs.map(format_duration)
    }

    fn matches_key(&self, key: &str) -> bool {
        let key = key.trim();
        if key.is_empty() {
            return false;
        }
        if self.id == key
            || self
                .id
                .strip_prefix("swarm:")
                .is_some_and(|rest| rest.eq_ignore_ascii_case(key))
            || self.conversation_id.as_deref() == Some(key)
            || self.role.eq_ignore_ascii_case(key)
        {
            return true;
        }
        is_sharded_group_member(&self.role, key)
            || self
                .id
                .strip_prefix("swarm:")
                .is_some_and(|rest| is_sharded_group_member(rest, key))
    }
}

fn is_sharded_group_member(candidate: &str, base: &str) -> bool {
    if candidate.len() <= base.len() + 1 || !candidate.is_char_boundary(base.len()) {
        return false;
    }
    let (head, tail) = candidate.split_at(base.len());
    head.eq_ignore_ascii_case(base)
        && tail
            .strip_prefix('-')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn bump_seq(seq: &mut u64) -> u64 {
    *seq = seq.wrapping_add(1);
    *seq
}

#[derive(Clone, Debug)]
pub(super) enum PendingSubagentOp {
    StopAll,
    StopIds(Vec<String>),
    SyncList,
    MessageSent {
        recipient: String,
    },
    ModelChanged {
        name: String,
        model: String,
        reasoning: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(super) enum Activity {
    Thought(String),
    Progress(String),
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

    pub(super) fn append_progress(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        match self.activity.last_mut() {
            Some(Activity::Progress(text)) => text.push_str(chunk),
            _ => self.activity.push(Activity::Progress(chunk.to_owned())),
        }
    }

    pub(crate) fn promote_answer_to_progress(&mut self) {
        let moved = std::mem::take(&mut self.assistant_text);
        let trimmed = moved.trim();
        if trimmed.is_empty() {
            return;
        }
        self.activity.push(Activity::Progress(trimmed.to_owned()));
    }

    pub(crate) fn latest_progress(&self) -> Option<&str> {
        self.activity.iter().rev().find_map(|item| match item {
            Activity::Progress(text) if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(crate) fn progress_count(&self) -> usize {
        self.activity
            .iter()
            .filter(|item| matches!(item, Activity::Progress(text) if !text.trim().is_empty()))
            .count()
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
    pub(crate) plan_explanation: Option<String>,
    pub(crate) plan_tool_call_ids: HashSet<String>,
    pub(crate) subagents: Vec<SubagentEntry>,
    pub(super) subagent_seq: u64,
    pub(crate) expanded_subagents: HashSet<String>,
    pub(super) pending_subagent_ops: HashMap<String, PendingSubagentOp>,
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
            plan_explanation: None,
            plan_tool_call_ids: HashSet::new(),
            subagents: Vec::new(),
            subagent_seq: 0,
            expanded_subagents: HashSet::new(),
            pending_subagent_ops: HashMap::new(),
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

    /// Resolve the parent session's active `(model, reasoning)` pair for subagents
    /// launched with `inherit` or an omitted model field.
    fn inherited_subagent_model_and_reasoning(&self) -> (Option<String>, Option<String>) {
        let raw_model = self.config_option("model").and_then(|opt| {
            opt.options
                .iter()
                .find(|c| c.value == opt.current_value)
                .map(|c| c.name.as_str())
                .or_else(|| {
                    (!opt.current_value.trim().is_empty()).then_some(opt.current_value.as_str())
                })
        });
        let raw_effort = ["thought_level", "reasoning_effort", "reasoning", "effort"]
            .into_iter()
            .find_map(|id| self.config_option(id))
            .and_then(|opt| {
                opt.options
                    .iter()
                    .find(|c| c.value == opt.current_value)
                    .map(|c| c.name.as_str())
                    .or_else(|| {
                        (!opt.current_value.trim().is_empty()).then_some(opt.current_value.as_str())
                    })
            });
        parse_subagent_model_and_reasoning(raw_model, raw_effort)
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

    pub(crate) fn active_subagent_count(&self) -> usize {
        self.subagents.iter().filter(|s| s.is_active()).count()
    }

    pub(crate) fn subagent_counts(&self) -> SubagentCounts {
        let mut counts = SubagentCounts {
            total: self.subagents.len(),
            ..Default::default()
        };
        for sub in &self.subagents {
            match sub.status {
                SubagentStatus::Active => counts.active += 1,
                SubagentStatus::Failed => counts.failed += 1,
                SubagentStatus::Completed => counts.completed += 1,
                SubagentStatus::Stopped => counts.stopped += 1,
            }
        }
        counts
    }

    /// Subagents ordered by status precedence (`Active` > `Failed` > `Completed` > `Stopped`),
    /// with the most recently updated entry first inside each group.
    pub(crate) fn ordered_subagents(&self) -> Vec<&SubagentEntry> {
        let mut ordered: Vec<&SubagentEntry> = self.subagents.iter().collect();
        ordered.sort_by_key(|s| (s.status.precedence(), std::cmp::Reverse(s.updated_seq)));
        ordered
    }

    pub(crate) fn apply_tool_call_subagent(&mut self, update: &ToolCallUpdate, replaying: bool) {
        if let Some(event) = &update.subagent_event {
            match event {
                SubagentEvent::Spawn(spawns) => {
                    let initial_output = useful_subagent_tool_output(
                        update.status,
                        update.output_preview.as_deref(),
                        update.subagent_conversation_id.as_deref(),
                    );
                    for spawn in spawns {
                        self.upsert_subagent_spawn(
                            &update.tool_call_id,
                            spawn,
                            initial_output.as_deref(),
                            replaying,
                        );
                    }
                }
                SubagentEvent::StopAll => {
                    self.handle_subagent_op(
                        &update.tool_call_id,
                        update.status,
                        PendingSubagentOp::StopAll,
                        None,
                        None,
                        replaying,
                    );
                }
                SubagentEvent::StopIds(ids) => {
                    self.handle_subagent_op(
                        &update.tool_call_id,
                        update.status,
                        PendingSubagentOp::StopIds(ids.clone()),
                        None,
                        None,
                        replaying,
                    );
                }
                SubagentEvent::SyncStates(sync) => match update.status {
                    ToolCallStatus::Completed => {
                        self.pending_subagent_ops.remove(&update.tool_call_id);
                        self.apply_subagent_sync(&sync.updates, sync.none_active, replaying);
                    }
                    ToolCallStatus::Failed => {
                        self.pending_subagent_ops.remove(&update.tool_call_id);
                    }
                    ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                        self.pending_subagent_ops
                            .insert(update.tool_call_id.clone(), PendingSubagentOp::SyncList);
                    }
                },
                SubagentEvent::MessageSent { recipient } => {
                    self.handle_subagent_op(
                        &update.tool_call_id,
                        update.status,
                        PendingSubagentOp::MessageSent {
                            recipient: recipient.clone(),
                        },
                        None,
                        None,
                        replaying,
                    );
                }
                SubagentEvent::ModelChanged {
                    name,
                    model,
                    reasoning,
                } => {
                    self.handle_subagent_op(
                        &update.tool_call_id,
                        update.status,
                        PendingSubagentOp::ModelChanged {
                            name: name.clone(),
                            model: model.clone(),
                            reasoning: reasoning.clone(),
                        },
                        None,
                        None,
                        replaying,
                    );
                }
            }
            return;
        }

        // Status/output-only `tool_call_update` where `name` was omitted.
        if self.pending_subagent_ops.contains_key(&update.tool_call_id) {
            match update.status {
                ToolCallStatus::Completed => {
                    if let Some(op) = self.pending_subagent_ops.remove(&update.tool_call_id) {
                        self.execute_subagent_op(
                            op,
                            update.subagent_sync.as_ref(),
                            update.output_preview.as_deref(),
                            replaying,
                        );
                    }
                }
                ToolCallStatus::Failed => {
                    self.pending_subagent_ops.remove(&update.tool_call_id);
                }
                ToolCallStatus::Pending | ToolCallStatus::InProgress => {}
            }
            return;
        }

        // Follow-up delta for an existing `invoke_subagent` or `swarm(add)` tool call:
        // record returned conversationId, output/error, or failure without marking an async launch as done.
        let delta_output = useful_subagent_tool_output(
            update.status,
            update.output_preview.as_deref(),
            update.subagent_conversation_id.as_deref(),
        );
        for existing in &mut self.subagents {
            if existing.id != update.tool_call_id
                && existing.launch_tool_call_id != update.tool_call_id
            {
                continue;
            }
            if existing.conversation_id.is_none()
                && existing.agent_type.as_deref() != Some("swarm")
                && let Some(cid) = &update.subagent_conversation_id
            {
                existing.conversation_id = Some(cid.clone());
            }
            if let Some(out) = &delta_output {
                existing.output = Some(out.clone());
            }
            if update.status == ToolCallStatus::Failed && existing.status == SubagentStatus::Active
            {
                existing.status = SubagentStatus::Failed;
                if !replaying && existing.duration_secs.is_none() {
                    existing.duration_secs = Some(existing.started_at.elapsed().as_secs().max(1));
                }
                existing.updated_seq = bump_seq(&mut self.subagent_seq);
            }
        }
    }

    pub(crate) fn apply_subagent_status_update(
        &mut self,
        update: &SubagentStatusUpdate,
        replaying: bool,
    ) {
        let existing_idx = self
            .subagents
            .iter()
            .position(|s| s.matches_key(&update.id));
        if let Some(idx) = existing_idx {
            let existing = &mut self.subagents[idx];
            if let Some(role) = &update.role
                && !role.is_empty()
            {
                existing.role = role.clone();
            }
            if let Some(model) = &update.model {
                existing.model = Some(model.clone());
                if update.reasoning.is_some() {
                    existing.reasoning = update.reasoning.clone();
                }
            } else if let Some(reasoning) = &update.reasoning {
                existing.reasoning = Some(reasoning.clone());
            }
            if let Some(detail) = &update.detail
                && !detail.is_empty()
            {
                existing.detail = detail.clone();
            }
            if let Some(out) = &update.output
                && !out.trim().is_empty()
            {
                existing.output = Some(out.clone());
            }
            if existing.status != update.status {
                let was_active = existing.status == SubagentStatus::Active;
                existing.status = update.status;
                if update.status == SubagentStatus::Active {
                    existing.started_at = Instant::now();
                    existing.duration_secs = None;
                    existing.replayed = replaying;
                } else if was_active && !replaying && existing.duration_secs.is_none() {
                    existing.duration_secs = Some(existing.started_at.elapsed().as_secs().max(1));
                }
                existing.updated_seq = bump_seq(&mut self.subagent_seq);
            }
            return;
        }
        let (model, reasoning) = if update.model.is_some() {
            (update.model.clone(), update.reasoning.clone())
        } else {
            let (inh_model, inh_reasoning) = self.inherited_subagent_model_and_reasoning();
            (inh_model, update.reasoning.clone().or(inh_reasoning))
        };
        let seq = bump_seq(&mut self.subagent_seq);
        let finished = update.status != SubagentStatus::Active;
        self.subagents.push(SubagentEntry {
            id: update.id.clone(),
            launch_tool_call_id: update.id.clone(),
            conversation_id: Some(update.id.clone()),
            role: update.role.clone().unwrap_or_else(|| "Subagent".to_owned()),
            agent_type: None,
            model,
            reasoning,
            detail: update.detail.clone().unwrap_or_default(),
            output: update.output.clone(),
            status: update.status,
            started_at: Instant::now(),
            duration_secs: (finished && !replaying).then_some(1),
            replayed: replaying,
            created_seq: seq,
            updated_seq: seq,
        });
    }

    fn handle_subagent_op(
        &mut self,
        tool_call_id: &str,
        status: ToolCallStatus,
        op: PendingSubagentOp,
        sync: Option<&SubagentSync>,
        output_preview: Option<&str>,
        replaying: bool,
    ) {
        match status {
            ToolCallStatus::Completed => {
                self.pending_subagent_ops.remove(tool_call_id);
                self.execute_subagent_op(op, sync, output_preview, replaying);
            }
            ToolCallStatus::Failed => {
                self.pending_subagent_ops.remove(tool_call_id);
            }
            ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                self.pending_subagent_ops
                    .insert(tool_call_id.to_owned(), op);
            }
        }
    }

    fn execute_subagent_op(
        &mut self,
        op: PendingSubagentOp,
        sync: Option<&SubagentSync>,
        output_preview: Option<&str>,
        replaying: bool,
    ) {
        match op {
            PendingSubagentOp::StopAll => self.stop_all_active_subagents(replaying),
            PendingSubagentOp::StopIds(ids) => self.stop_subagents_by_ids(&ids, replaying),
            PendingSubagentOp::SyncList => {
                if let Some(sync) = sync {
                    self.apply_subagent_sync(&sync.updates, sync.none_active, replaying);
                } else {
                    let parsed = parse_subagent_list_output(None, output_preview);
                    self.apply_subagent_sync(&parsed.updates, parsed.none_active, replaying);
                }
            }
            PendingSubagentOp::MessageSent { recipient } => {
                for sub in &mut self.subagents {
                    if sub.matches_key(&recipient) && sub.status == SubagentStatus::Completed {
                        sub.status = SubagentStatus::Active;
                        sub.started_at = Instant::now();
                        sub.duration_secs = None;
                        sub.replayed = replaying;
                        sub.updated_seq = bump_seq(&mut self.subagent_seq);
                    }
                }
            }
            PendingSubagentOp::ModelChanged {
                name,
                model,
                reasoning,
            } => {
                let is_all = name.eq_ignore_ascii_case("all");
                for sub in &mut self.subagents {
                    let matched = if is_all {
                        sub.agent_type.as_deref() == Some("swarm")
                            && sub.status != SubagentStatus::Stopped
                    } else {
                        sub.matches_key(&name)
                    };
                    if matched {
                        sub.model = Some(model.clone());
                        sub.reasoning = reasoning.clone();
                    }
                }
            }
        }
    }

    fn upsert_subagent_spawn(
        &mut self,
        launch_tool_call_id: &str,
        spawn: &SubagentSpawn,
        initial_output: Option<&str>,
        replaying: bool,
    ) {
        let (resolved_model, resolved_reasoning) = if spawn.model.is_some() {
            (spawn.model.clone(), spawn.reasoning.clone())
        } else {
            let (inh_model, inh_reasoning) = self.inherited_subagent_model_and_reasoning();
            (inh_model, spawn.reasoning.clone().or(inh_reasoning))
        };
        let existing_idx = self.subagents.iter().position(|s| {
            s.id == spawn.id
                || spawn
                    .conversation_id
                    .as_deref()
                    .is_some_and(|cid| s.conversation_id.as_deref() == Some(cid))
        });
        if let Some(idx) = existing_idx {
            let existing = &mut self.subagents[idx];
            if existing.conversation_id.is_none() && spawn.conversation_id.is_some() {
                existing.conversation_id = spawn.conversation_id.clone();
            }
            if !spawn.role.is_empty() && spawn.role != "Subagent" {
                existing.role = spawn.role.clone();
            }
            if spawn.agent_type.is_some() {
                existing.agent_type = spawn.agent_type.clone();
            }
            if spawn.model.is_some() {
                existing.model = spawn.model.clone();
                existing.reasoning = spawn.reasoning.clone();
            } else {
                if existing.model.is_none() {
                    existing.model = resolved_model;
                }
                if existing.reasoning.is_none() {
                    existing.reasoning = resolved_reasoning;
                }
            }
            if !spawn.detail.is_empty() {
                existing.detail = spawn.detail.clone();
            }
            if let Some(out) = initial_output {
                existing.output = Some(out.to_owned());
            }
            let is_new_launch = existing.launch_tool_call_id != launch_tool_call_id;
            if is_new_launch {
                existing.launch_tool_call_id = launch_tool_call_id.to_owned();
            }
            if spawn.failed && existing.status != SubagentStatus::Failed {
                existing.status = SubagentStatus::Failed;
                if !replaying && existing.duration_secs.is_none() {
                    existing.duration_secs = Some(existing.started_at.elapsed().as_secs().max(1));
                }
                existing.updated_seq = bump_seq(&mut self.subagent_seq);
            } else if !spawn.failed && is_new_launch && existing.status != SubagentStatus::Active {
                existing.status = SubagentStatus::Active;
                existing.started_at = Instant::now();
                existing.duration_secs = None;
                existing.replayed = replaying;
                existing.updated_seq = bump_seq(&mut self.subagent_seq);
            }
            return;
        }

        let seq = bump_seq(&mut self.subagent_seq);
        let status = if spawn.failed {
            SubagentStatus::Failed
        } else {
            SubagentStatus::Active
        };
        self.subagents.push(SubagentEntry {
            id: spawn.id.clone(),
            launch_tool_call_id: launch_tool_call_id.to_owned(),
            conversation_id: spawn.conversation_id.clone(),
            role: spawn.role.clone(),
            agent_type: spawn.agent_type.clone(),
            model: resolved_model,
            reasoning: resolved_reasoning,
            detail: spawn.detail.clone(),
            output: initial_output.map(str::to_owned),
            status,
            started_at: Instant::now(),
            duration_secs: (spawn.failed && !replaying).then_some(1),
            replayed: replaying,
            created_seq: seq,
            updated_seq: seq,
        });
    }

    fn stop_all_active_subagents(&mut self, replaying: bool) {
        for sub in &mut self.subagents {
            if sub.status == SubagentStatus::Active {
                sub.status = SubagentStatus::Stopped;
                if !replaying && sub.duration_secs.is_none() {
                    sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                }
                sub.updated_seq = bump_seq(&mut self.subagent_seq);
            }
        }
    }

    fn stop_subagents_by_ids(&mut self, ids: &[String], replaying: bool) {
        for sub in &mut self.subagents {
            if sub.status != SubagentStatus::Stopped && ids.iter().any(|id| sub.matches_key(id)) {
                sub.status = SubagentStatus::Stopped;
                if !replaying && sub.duration_secs.is_none() {
                    sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                }
                sub.updated_seq = bump_seq(&mut self.subagent_seq);
            }
        }
    }

    fn apply_subagent_sync(
        &mut self,
        updates: &[(String, SubagentStatus)],
        none_active: bool,
        replaying: bool,
    ) {
        for (key, next_status) in updates {
            for sub in &mut self.subagents {
                if sub.matches_key(key) && sub.status != *next_status {
                    let was_active = sub.status == SubagentStatus::Active;
                    sub.status = *next_status;
                    if *next_status == SubagentStatus::Active {
                        sub.started_at = Instant::now();
                        sub.duration_secs = None;
                        sub.replayed = replaying;
                    } else if was_active && !replaying && sub.duration_secs.is_none() {
                        sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                    }
                    sub.updated_seq = bump_seq(&mut self.subagent_seq);
                }
            }
        }
        if none_active {
            for sub in &mut self.subagents {
                if sub.status == SubagentStatus::Active {
                    sub.status = SubagentStatus::Completed;
                    if !replaying && sub.duration_secs.is_none() {
                        sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                    }
                    sub.updated_seq = bump_seq(&mut self.subagent_seq);
                }
            }
        }
    }

    /// Reconcile an incoming subagent message when it references a tracked conversationId,
    /// preserving its output on the subagent card and marking active subagents completed.
    pub(crate) fn reconcile_subagent_message(&mut self, text: &str, replaying: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() || self.subagents.is_empty() {
            return;
        }
        for sub in &mut self.subagents {
            if let Some(cid) = sub.conversation_id.as_deref()
                && cid.len() >= 6
                && trimmed.contains(cid)
            {
                let snippet = bound_subagent_output(trimmed);
                if !snippet.is_empty() {
                    sub.output = Some(snippet);
                }
                if sub.status == SubagentStatus::Active {
                    sub.status = SubagentStatus::Completed;
                    if !replaying && sub.duration_secs.is_none() {
                        sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                    }
                    sub.updated_seq = bump_seq(&mut self.subagent_seq);
                }
            }
        }
    }

    /// Historical sessions loaded from disk are idle; settle any still-active replayed entries.
    pub(crate) fn settle_replayed_subagents(&mut self) {
        if self.is_working() {
            return;
        }
        for sub in &mut self.subagents {
            if sub.status == SubagentStatus::Active && sub.replayed {
                sub.status = SubagentStatus::Completed;
                sub.duration_secs = None;
            }
        }
        self.pending_subagent_ops.clear();
    }

    /// ACP `session/prompt` returns only after the turn (including awaited subagents) finishes.
    /// Settle any remaining active subagents so elapsed timers freeze instead of ticking forever.
    pub(crate) fn settle_turn_subagents(&mut self, stop_reason: &str) {
        let next_status = if stop_reason == "cancelled"
            || stop_reason == "canceled"
            || stop_reason.starts_with("error: ")
        {
            SubagentStatus::Stopped
        } else {
            SubagentStatus::Completed
        };
        for sub in &mut self.subagents {
            if sub.status == SubagentStatus::Active {
                sub.status = next_status;
                if !sub.replayed && sub.duration_secs.is_none() {
                    sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                }
                sub.updated_seq = bump_seq(&mut self.subagent_seq);
            }
        }
        self.pending_subagent_ops.clear();
    }

    pub(crate) fn stop_active_subagents_on_exit(&mut self) {
        self.stop_all_active_subagents(false);
        self.pending_subagent_ops.clear();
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
        self.plan_explanation = None;
        self.plan_tool_call_ids.clear();
        self.subagents.clear();
        self.subagent_seq = 0;
        self.expanded_subagents.clear();
        self.pending_subagent_ops.clear();
        self.session_title = None;
        self.usage = UsageInfo::default();
        self.composer_menu = None;
        self.autocomplete = None;
        self.popover = None;
        self.table_sorts.clear();
        self.active_copy = None;
    }
}

fn bound_subagent_output(raw: &str) -> String {
    const MAX_BYTES: usize = 4000;
    let trimmed = raw.trim();
    if trimmed.len() <= MAX_BYTES {
        return trimmed.to_owned();
    }
    let mut end = MAX_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = trimmed[..end].to_owned();
    out.push_str("\n… (truncated)");
    out
}

fn useful_subagent_tool_output(
    status: ToolCallStatus,
    output_preview: Option<&str>,
    conversation_id: Option<&str>,
) -> Option<String> {
    let text = output_preview?.trim();
    if text.is_empty() {
        return None;
    }
    // Always preserve error output when a subagent launch fails.
    if status == ToolCallStatus::Failed {
        return Some(bound_subagent_output(text));
    }
    // Ignore short launch receipts that only echo a conversation ID.
    if let Some(cid) = conversation_id
        && text.len() <= cid.len() + 64
        && text.contains(cid)
        && !text.contains('\n')
    {
        return None;
    }
    Some(bound_subagent_output(text))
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
            name: "tools".into(),
            description: "Browse capabilities and skills.".into(),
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

    #[test]
    fn subagent_lifecycle_keeps_background_agents_active_and_orders_by_precedence() {
        use crate::services::agy::protocol::{SessionUpdate, parse_session_update};

        let ws = std::path::Path::new(r"C:\repo");
        let mut state = AgyState::default();
        let apply = |state: &mut AgyState, update: serde_json::Value, replaying: bool| {
            let params = serde_json::json!({"sessionId": "s1", "update": update});
            let (_, event) = parse_session_update(&params, ws).unwrap();
            match event {
                SessionUpdate::ToolCall(tc) | SessionUpdate::ToolCallDelta(tc) => {
                    state.apply_tool_call_subagent(&tc, replaying);
                }
                _ => unreachable!(),
            }
        };

        // Launch 4 subagents; invoke_subagent completing only means launch succeeded.
        for (tc_id, role, cid) in [
            ("tc-stopped", "Stopped Auditor", "conv-11111111"),
            ("tc-done", "Done Auditor", "conv-22222222"),
            ("tc-failed", "Failed Auditor", "conv-33333333"),
            ("tc-active", "Active Auditor", "conv-44444444"),
        ] {
            apply(
                &mut state,
                serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": tc_id,
                    "name": "invoke_subagent",
                    "status": "in_progress",
                    "args": {
                        "Role": role,
                        "TypeName": "research",
                        "Model": "Gemini Helium (High)",
                        "Prompt": "Audit `C:\\repo\\src\\main.rs`"
                    }
                }),
                false,
            );
            let final_status = if tc_id == "tc-failed" {
                "failed"
            } else {
                "completed"
            };
            // Status/output-only delta omitting `name` and `args`.
            apply(
                &mut state,
                serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tc_id,
                    "status": final_status,
                    "rawOutput": { "conversationId": cid }
                }),
                false,
            );
        }

        assert_eq!(state.active_subagent_count(), 3);
        assert_eq!(state.subagent_counts().failed, 1);

        // One subagent finishes and sends its report containing its conversationId.
        state.reconcile_subagent_message("Message from conv-22222222: Audit complete.", false);
        assert_eq!(state.active_subagent_count(), 2);
        assert_eq!(state.subagent_counts().completed, 1);

        // Two-phase manage_subagents kill (in_progress with args, then status-only completed).
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-kill-one",
                "name": "manage_subagents",
                "status": "in_progress",
                "args": { "Action": "kill", "ConversationIds": ["conv-11111111"] }
            }),
            false,
        );
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-kill-one",
                "status": "completed"
            }),
            false,
        );

        let ordered_roles: Vec<&str> = state
            .ordered_subagents()
            .into_iter()
            .map(|s| s.role.as_str())
            .collect();
        assert_eq!(
            ordered_roles,
            vec![
                "Active Auditor",
                "Failed Auditor",
                "Done Auditor",
                "Stopped Auditor"
            ]
        );
        assert_eq!(
            state.subagent_counts().summary_text(),
            "1 active · 1 failed · 1 done · 1 stopped"
        );

        // kill_all stops the remaining active subagent.
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-kill-all",
                "name": "manage_subagents",
                "status": "completed",
                "args": { "Action": "kill_all" }
            }),
            false,
        );
        assert_eq!(state.active_subagent_count(), 0);
        assert_eq!(state.subagent_counts().stopped, 2);

        // Replayed session settles active entries without fake 1s durations.
        state.reset_conversation();
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-old",
                "name": "invoke_subagent",
                "status": "completed",
                "args": { "Role": "Old Auditor", "Prompt": "Past audit" }
            }),
            true,
        );
        state.settle_replayed_subagents();
        assert_eq!(state.active_subagent_count(), 0);
        assert_eq!(state.subagents[0].status, SubagentStatus::Completed);
        assert_eq!(state.subagents[0].display_duration(), None);
    }

    #[test]
    fn swarm_subagents_handle_respawn_failed_delta_all_model_and_strict_matching() {
        use crate::services::agy::protocol::{SessionUpdate, parse_session_update};

        let ws = std::path::Path::new(r"C:\repo");
        let mut state = AgyState::default();
        let apply = |state: &mut AgyState, update: serde_json::Value| {
            let params = serde_json::json!({"sessionId": "s1", "update": update});
            let (_, event) = parse_session_update(&params, ws).unwrap();
            match event {
                SessionUpdate::ToolCall(tc) | SessionUpdate::ToolCallDelta(tc) => {
                    state.apply_tool_call_subagent(&tc, false);
                }
                _ => unreachable!(),
            }
        };

        // Spawn two sharded swarm workers and an unrelated hyphenated role.
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-swarm-1",
                "name": "swarm",
                "status": "completed",
                "args": { "action": "add", "name": "code", "n": 2, "brief": "Audit modules" }
            }),
        );
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-reviewer",
                "name": "invoke_subagent",
                "status": "completed",
                "args": { "Role": "code-reviewer", "Prompt": "Review PR" }
            }),
        );

        // Mentioning a swarm worker name in a user message must not mark it completed.
        state.reconcile_subagent_message("Please ask code-1 to double check", false);
        assert_eq!(state.active_subagent_count(), 3);

        // Switching model for "all" updates swarm workers only.
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-model",
                "name": "swarm",
                "status": "completed",
                "args": { "action": "model", "name": "all", "model": "pro" }
            }),
        );
        assert_eq!(state.subagents[0].model.as_deref(), Some("Pro"));
        assert_eq!(state.subagents[1].model.as_deref(), Some("Pro"));
        assert_eq!(state.subagents[2].model, None);

        // Killing group "code" stops code-1 and code-2, NOT "code-reviewer".
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-kill-code",
                "name": "swarm",
                "status": "completed",
                "args": { "action": "kill", "name": "code" }
            }),
        );
        assert_eq!(state.subagents[0].status, SubagentStatus::Stopped);
        assert_eq!(state.subagents[1].status, SubagentStatus::Stopped);
        assert_eq!(state.subagents[2].status, SubagentStatus::Active);

        // Re-adding "code-1" with a new tool_call_id reactivates it.
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-swarm-respawn",
                "name": "swarm",
                "status": "in_progress",
                "args": { "action": "add", "name": "code-1", "brief": "Retry" }
            }),
        );
        assert_eq!(state.subagents[0].status, SubagentStatus::Active);

        // A nameless failed delta for that swarm launch marks it Failed.
        apply(
            &mut state,
            serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-swarm-respawn",
                "status": "failed"
            }),
        );
        assert_eq!(state.subagents[0].status, SubagentStatus::Failed);
    }

    #[test]
    fn subagent_output_and_progress_vs_final_answer_are_preserved() {
        use crate::services::agy::protocol::SubagentStatusUpdate;

        let mut state = AgyState::default();
        state.apply_subagent_status_update(
            &SubagentStatusUpdate {
                id: "conv-sub-1".into(),
                role: Some("Verifier".into()),
                model: Some("Helium".into()),
                reasoning: Some("High".into()),
                detail: Some("Run checks".into()),
                status: SubagentStatus::Active,
                output: None,
            },
            false,
        );
        state.reconcile_subagent_message("conv-sub-1: All 12 checks passed.", false);
        assert_eq!(state.subagents[0].status, SubagentStatus::Completed);
        assert_eq!(
            state.subagents[0].output.as_deref(),
            Some("conv-sub-1: All 12 checks passed.")
        );

        let mut turn = ConversationTurn::new(1, "Fix bug".into(), Vec::new());
        turn.assistant_text.push_str("Inspecting protocol.rs...");
        turn.promote_answer_to_progress();
        assert!(turn.assistant_text.is_empty());
        assert_eq!(turn.progress_count(), 1);
        assert_eq!(turn.latest_progress(), Some("Inspecting protocol.rs..."));
        turn.assistant_text.push_str("Fixed the bug cleanly.");
        assert_eq!(turn.assistant_text, "Fixed the bug cleanly.");
    }

    #[test]
    fn subagent_inherits_parent_model_and_settles_on_turn_finish() {
        use crate::services::agy::protocol::{
            ConfigChoice, ConfigOption, SessionUpdate, parse_session_update,
        };

        let ws = std::path::Path::new(r"C:\repo");
        let mut state = AgyState::default();
        state.config_options = vec![
            ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: "neon".into(),
                options: vec![ConfigChoice {
                    value: "neon".into(),
                    name: "Gemini Neon".into(),
                    description: None,
                }],
            },
            ConfigOption {
                id: "thought_level".into(),
                name: "Thinking".into(),
                category: "thought_level".into(),
                current_value: "high".into(),
                options: vec![ConfigChoice {
                    value: "high".into(),
                    name: "High".into(),
                    description: None,
                }],
            },
        ];

        let params = serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-inh",
                "name": "invoke_subagent",
                "status": "completed",
                "args": {
                    "Role": "UI Test Worker Alpha",
                    "TypeName": "research",
                    "Prompt": "Reply immediately"
                }
            }
        });
        let (_, SessionUpdate::ToolCall(tc)) = parse_session_update(&params, ws).unwrap() else {
            panic!("expected tool call");
        };
        state.apply_tool_call_subagent(&tc, false);

        assert_eq!(state.subagents.len(), 1);
        assert_eq!(state.subagents[0].model.as_deref(), Some("Neon"));
        assert_eq!(state.subagents[0].reasoning.as_deref(), Some("High"));
        assert_eq!(state.active_subagent_count(), 1);

        state.settle_turn_subagents("end_turn");
        assert_eq!(state.active_subagent_count(), 0);
        assert_eq!(state.subagents[0].status, SubagentStatus::Completed);
        assert!(state.subagents[0].duration_secs.is_some());

        // Cancelled turns settle active subagents as Stopped rather than Completed.
        let params2 = serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-cancel",
                "name": "invoke_subagent",
                "status": "completed",
                "args": {
                    "Role": "UI Test Worker Beta",
                    "TypeName": "research",
                    "Model": "Gemini Carbon (Low)",
                    "Prompt": "Long task"
                }
            }
        });
        let (_, SessionUpdate::ToolCall(tc2)) = parse_session_update(&params2, ws).unwrap() else {
            panic!("expected tool call");
        };
        state.apply_tool_call_subagent(&tc2, false);
        assert_eq!(state.subagents[1].model.as_deref(), Some("Carbon"));
        assert_eq!(state.subagents[1].reasoning.as_deref(), Some("Low"));

        state.settle_turn_subagents("cancelled");
        assert_eq!(state.active_subagent_count(), 0);
        assert_eq!(state.subagents[1].status, SubagentStatus::Stopped);
    }
}
