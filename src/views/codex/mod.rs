//! Native Codex tab backed by `codex app-server`, matching Antigravity's visual language.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, Div, Entity, EventEmitter, ExternalPaths,
    FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton, PathPromptOptions, Pixels,
    Render, Rgba, ScrollHandle, SharedString, Stateful, Subscription, Task, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

use crate::services::agent_bridge::{
    AgentStatus, ModelSetup, TurnSnapshot, TurnState, WorkerModel,
};
use crate::services::agy::context::{self, ContextAttachment};
use crate::services::agy::protocol::{
    PlanEntry, PlanStatus, SubagentStatus, parse_subagent_model_and_reasoning,
};
use crate::services::clipboard;
use crate::services::codex::{
    CodexAccess, CodexApprovalDecision, CodexApprovalKind, CodexApprovalPolicy,
    CodexApprovalRequest, CodexDiffLine, CodexEditPreview, CodexEvent, CodexImageInput,
    CodexSubagentUpdate, CodexToolInfo, CodexToolKind, CodexTurnStatus, CodexUsage, CodexWorker,
};
use crate::services::elicitation::{ElicitationResponse, UserInputQuestion, UserInputRequest};
use crate::theme::{self, terminal_manager as chrome};
use crate::views::agent_ui::{
    self, ElicitationPromptState, InteractivePrompt, PromptHost, UserInputPromptState,
};
use crate::views::agy::state::{
    AutocompleteState, CopyTarget, SubagentCounts, SubagentEntry, TableSort, TableSortDir,
    detect_autocomplete_trigger, format_duration,
};
use crate::views::controls::{
    ButtonVariant, FocusVisible, button, detail_text, icon_button, icon_svg, text_tooltip,
};
use crate::views::markdown::{self, MarkdownHost, MarkdownLinkAction};

mod attachments;
mod catalog;
mod composer;
use catalog::Catalog;

pub(super) const ICON: &str = "icons/codex.svg";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CodexPaneEvent {
    OpenFile(PathBuf),
    MetadataChanged,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Connection {
    Starting,
    Ready,
    Disconnected,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Working,
    NeedsApproval,
    NeedsInput,
    Stopping,
    Complete,
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CodexPopover {
    Tasks,
    Subagents,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolStatus {
    Running,
    Complete,
    Failed,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerMenu {
    AddContext,
    Access,
    Model,
    Effort,
}

pub(super) enum Activity {
    Thought(String),
    Progress { id: String, text: String },
    Tool(usize),
}

pub(super) struct Tool {
    pub(super) id: String,
    pub(super) kind: CodexToolKind,
    pub(super) title: SharedString,
    pub(super) file_path: Option<String>,
    pub(super) output_preview: Option<String>,
    pub(super) edit: Option<CodexEditPreview>,
    pub(super) status: ToolStatus,
    pub(super) started_at: Instant,
    pub(super) duration_secs: Option<u64>,
}

impl Tool {
    fn verb(&self) -> &'static str {
        let running = self.status == ToolStatus::Running;
        match self.kind {
            CodexToolKind::Command => {
                if running {
                    "Running"
                } else {
                    "Ran"
                }
            }
            CodexToolKind::FileChange => {
                if running {
                    "Editing"
                } else {
                    "Edited"
                }
            }
            CodexToolKind::Tool => {
                if running {
                    "Running"
                } else {
                    "Ran"
                }
            }
            CodexToolKind::WebSearch => {
                if running {
                    "Searching"
                } else {
                    "Searched"
                }
            }
            CodexToolKind::Agent => {
                if running {
                    "Coordinating"
                } else {
                    "Coordinated"
                }
            }
        }
    }

    fn elapsed_secs(&self) -> u64 {
        self.duration_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs())
    }
}

pub(super) struct QueuedPrompt {
    references: Vec<serde_json::Value>,
    pub(super) text: String,
    pub(super) attachments: Vec<ContextAttachment>,
}

pub(super) struct Turn {
    pub(super) id: u64,
    pub(super) prompt: SharedString,
    pub(super) attachments: Vec<ContextAttachment>,
    pub(super) answer: String,
    pub(super) proposed_plan: Option<(String, String)>,
    pub(super) activity: Vec<Activity>,
    pub(super) tools: Vec<Tool>,
    pub(super) activity_expanded: bool,
    pub(super) expanded_tool_ids: HashSet<String>,
    pub(super) new_connection: bool,
    pub(super) status: Status,
    pub(super) error: Option<SharedString>,
    pub(super) started_at: Instant,
    pub(super) elapsed_secs: Option<u64>,
}

impl Turn {
    fn new(
        id: u64,
        prompt: impl Into<SharedString>,
        attachments: Vec<ContextAttachment>,
        new_connection: bool,
        status: Status,
    ) -> Self {
        Self {
            id,
            prompt: prompt.into(),
            attachments,
            answer: String::new(),
            proposed_plan: None,
            activity: Vec::new(),
            tools: Vec::new(),
            activity_expanded: false,
            expanded_tool_ids: HashSet::new(),
            new_connection,
            status,
            error: None,
            started_at: Instant::now(),
            elapsed_secs: None,
        }
    }

    fn elapsed_secs(&self) -> u64 {
        self.elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs())
    }

    fn append_thought(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        if let Some(Activity::Thought(existing)) = self.activity.last_mut() {
            existing.push_str(chunk);
        } else {
            self.activity.push(Activity::Thought(chunk.to_owned()));
        }
    }

    fn append_progress(&mut self, id: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(Activity::Progress { text, .. }) =
            self.activity.iter_mut().rev().find(
                |item| matches!(item, Activity::Progress { id: existing, .. } if existing == id),
            )
        {
            text.push_str(delta);
        } else {
            self.activity.push(Activity::Progress {
                id: id.to_owned(),
                text: delta.to_owned(),
            });
        }
    }

    pub(super) fn complete_progress(&mut self, id: &str, content: &str) {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(Activity::Progress { text, .. }) =
            self.activity.iter_mut().rev().find(
                |item| matches!(item, Activity::Progress { id: existing, .. } if existing == id),
            )
        {
            *text = trimmed.to_owned();
        } else {
            self.activity.push(Activity::Progress {
                id: id.to_owned(),
                text: trimmed.to_owned(),
            });
        }
    }

    fn promote_answer_to_progress(&mut self) {
        let moved = std::mem::take(&mut self.answer);
        let trimmed = moved.trim();
        if trimmed.is_empty() {
            return;
        }
        let seq = self.activity.len();
        self.activity.push(Activity::Progress {
            id: format!("promoted-{seq}"),
            text: trimmed.to_owned(),
        });
    }

    fn latest_progress(&self) -> Option<&str> {
        self.activity.iter().rev().find_map(|item| match item {
            Activity::Progress { text, .. } if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        })
    }

    #[cfg(test)]
    fn progress_count(&self) -> usize {
        self.activity
            .iter()
            .filter(
                |item| matches!(item, Activity::Progress { text, .. } if !text.trim().is_empty()),
            )
            .count()
    }

    fn upsert_tool(&mut self, info: CodexToolInfo, status: ToolStatus) {
        let now_finished = status != ToolStatus::Running;
        if let Some(tool) = self.tools.iter_mut().find(|tool| tool.id == info.id) {
            if !info.title.is_empty() {
                tool.title = info.title.into();
            }
            if info.file_path.is_some() {
                tool.file_path = info.file_path;
            }
            if info.output_preview.is_some() {
                tool.output_preview = info.output_preview;
            }
            if info.edit.is_some() {
                tool.edit = info.edit;
            }
            tool.status = status;
            if now_finished && tool.duration_secs.is_none() {
                tool.duration_secs = Some(tool.started_at.elapsed().as_secs());
            }
        } else {
            let idx = self.tools.len();
            self.tools.push(Tool {
                id: info.id,
                kind: info.kind,
                title: info.title.into(),
                file_path: info.file_path,
                output_preview: info.output_preview,
                edit: info.edit,
                status,
                started_at: Instant::now(),
                duration_secs: now_finished.then_some(0),
            });
            self.activity.push(Activity::Tool(idx));
        }
    }

    fn append_tool_output(&mut self, id: &str, delta: &str) {
        let Some(tool) = self.tools.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let buf = tool.output_preview.get_or_insert_with(String::new);
        if buf.len() < 8192 {
            buf.push_str(delta);
        }
    }

    fn finish(&mut self, status: Status, error: Option<String>) {
        self.status = status;
        self.error = error.map(Into::into);
        self.elapsed_secs = Some(self.started_at.elapsed().as_secs().max(1));
        for tool in &mut self.tools {
            if tool.status == ToolStatus::Running {
                tool.status = ToolStatus::Stopped;
                tool.duration_secs = Some(tool.started_at.elapsed().as_secs());
            }
        }
    }
}

pub(super) struct CodexPane {
    bridge_server: Option<crate::services::capabilities::Server>,
    chat_generation: u64,
    delegated: bool,
    injected_instructions: Option<String>,
    pub(super) model_setup: ModelSetup,
    servers: Vec<crate::services::capabilities::Server>,
    capabilities: super::capabilities::Overlay,
    references: Vec<(String, serde_json::Value)>,
    workspace: PathBuf,
    git_branch: Option<SharedString>,
    focus_handle: FocusHandle,
    preview_focus: FocusHandle,
    image_preview: Option<(String, Arc<gpui::Image>)>,
    input: Entity<InputState>,
    history_search: Entity<InputState>,
    catalog: Catalog,
    stream_scroll: ScrollHandle,
    history_scroll: ScrollHandle,
    menu_trigger: Option<Bounds<Pixels>>,
    composer_menu: Option<ComposerMenu>,
    autocomplete: Option<AutocompleteState>,
    attachments: Vec<ContextAttachment>,
    paste_counter: usize,
    composer_has_text: bool,
    suppress_autocomplete_once: bool,
    queued: Vec<QueuedPrompt>,
    usage: CodexUsage,
    viewing_history: bool,
    search_open: bool,
    banner_notice: Option<SharedString>,
    worker: Option<CodexWorker>,
    events: Option<Task<()>>,
    tick_task: Option<Task<()>>,
    connection: Connection,
    error: Option<SharedString>,
    turns: Vec<Turn>,
    next_turn: u64,
    restarted: bool,
    active_copy: Option<CopyTarget>,
    copy_gen: u64,
    copied_task: Option<Task<()>>,
    table_sorts: HashMap<(u64, usize), TableSort>,
    file_search_cancel: Option<Arc<AtomicBool>>,
    file_search_gen: u64,
    _file_search_task: Option<Task<()>>,
    demo: bool,
    access: CodexAccess,
    approval_policy: CodexApprovalPolicy,
    plan: Vec<PlanEntry>,
    plan_explanation: Option<String>,
    subagents: Vec<SubagentEntry>,
    subagent_seq: u64,
    expanded_subagents: HashSet<String>,
    popover: Option<CodexPopover>,
    pending_approvals: Vec<CodexApprovalRequest>,
    pending_prompts: Vec<InteractivePrompt>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<CodexPaneEvent> for CodexPane {}

impl PromptHost for CodexPane {
    fn prompt_prefix(&self) -> &'static str {
        "codex"
    }

    fn interactive_prompt_mut(&mut self, idx: usize) -> Option<&mut InteractivePrompt> {
        self.pending_prompts.get_mut(idx)
    }

    fn submit_interactive_prompt(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.pending_prompts.get(idx) else {
            return;
        };
        let req_id = prompt.request_id().clone();
        match prompt {
            InteractivePrompt::UserInput(state) => match state.build_answers(cx) {
                Ok(answers) => {
                    self.pending_prompts.remove(idx);
                    if let Some(worker) = &self.worker
                        && let Err(err) = worker.respond_user_input(req_id, answers)
                    {
                        self.banner_notice = Some(err.into());
                    }
                    self.sync_turn_attention_status();
                    self.changed(cx);
                }
                Err(msg) => {
                    if let Some(InteractivePrompt::UserInput(st)) =
                        self.pending_prompts.get_mut(idx)
                    {
                        st.error = Some(msg.into());
                    }
                    cx.notify();
                }
            },
            InteractivePrompt::QuickQuestions(state) => match state.format_reply_text(cx) {
                Ok(reply) => {
                    self.pending_prompts.remove(idx);
                    self.dispatch_prompt(reply, Vec::new(), vec![], window, cx);
                }
                Err(msg) => {
                    if let Some(InteractivePrompt::QuickQuestions(st)) =
                        self.pending_prompts.get_mut(idx)
                    {
                        st.error = Some(msg.into());
                    }
                    cx.notify();
                }
            },
            InteractivePrompt::Elicitation(state) => match state.build_content(cx) {
                Ok(content) => {
                    self.pending_prompts.remove(idx);
                    if let Some(worker) = &self.worker
                        && let Err(err) =
                            worker.respond_elicitation(req_id, ElicitationResponse::Accept(content))
                    {
                        self.banner_notice = Some(err.into());
                    }
                    self.sync_turn_attention_status();
                    self.changed(cx);
                }
                Err(msg) => {
                    if let Some(InteractivePrompt::Elicitation(st)) =
                        self.pending_prompts.get_mut(idx)
                    {
                        st.error = Some(msg.into());
                    }
                    cx.notify();
                }
            },
        }
    }

    fn dismiss_interactive_prompt(&mut self, idx: usize, cancel: bool, cx: &mut Context<Self>) {
        if idx >= self.pending_prompts.len() {
            return;
        }
        let prompt = self.pending_prompts.remove(idx);
        let req_id = prompt.request_id().clone();
        if let Some(worker) = &self.worker {
            let res = match prompt {
                InteractivePrompt::UserInput(_) => {
                    worker.respond_user_input(req_id, HashMap::new())
                }
                InteractivePrompt::QuickQuestions(_) => Ok(()),
                InteractivePrompt::Elicitation(_) => {
                    let response = if cancel {
                        ElicitationResponse::Cancel
                    } else {
                        ElicitationResponse::Decline
                    };
                    worker.respond_elicitation(req_id, response)
                }
            };
            if let Err(err) = res {
                self.banner_notice = Some(err.into());
            }
        }
        self.sync_turn_attention_status();
        self.changed(cx);
    }

    fn open_prompt_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Some(safe) = crate::services::elicitation::validate_safe_external_url(url) {
            cx.open_url(safe);
        } else {
            self.banner_notice = Some("Blocked unsafe link.".into());
            cx.notify();
        }
    }
}

impl MarkdownHost for CodexPane {
    fn id_prefix(&self) -> &'static str {
        "codex"
    }

    fn active_copy(&self) -> Option<&CopyTarget> {
        self.active_copy.as_ref()
    }

    fn table_sort(&self, turn_id: u64, offset: usize) -> Option<TableSort> {
        self.table_sorts.get(&(turn_id, offset)).copied()
    }

    fn copy_text(&mut self, target: CopyTarget, text: String, cx: &mut Context<Self>) {
        CodexPane::copy_text(self, target, text, cx);
    }

    fn cycle_table_sort(
        &mut self,
        turn_id: u64,
        offset: usize,
        col: usize,
        cx: &mut Context<Self>,
    ) {
        let key = (turn_id, offset);
        match self.table_sorts.get(&key).copied() {
            Some(TableSort {
                col: c,
                dir: TableSortDir::Asc,
            }) if c == col => {
                self.table_sorts.insert(
                    key,
                    TableSort {
                        col,
                        dir: TableSortDir::Desc,
                    },
                );
            }
            Some(TableSort {
                col: c,
                dir: TableSortDir::Desc,
            }) if c == col => {
                self.table_sorts.remove(&key);
            }
            _ => {
                self.table_sorts.insert(
                    key,
                    TableSort {
                        col,
                        dir: TableSortDir::Asc,
                    },
                );
            }
        }
        cx.notify();
    }

    fn reset_table_sort(&mut self, turn_id: u64, offset: usize, cx: &mut Context<Self>) {
        self.table_sorts.remove(&(turn_id, offset));
        cx.notify();
    }

    fn open_markdown_link(&mut self, destination: &str, cx: &mut Context<Self>) {
        match markdown::resolve_markdown_link(&self.workspace, destination) {
            Ok(MarkdownLinkAction::OpenUrl(url)) => cx.open_url(&url),
            Ok(MarkdownLinkAction::OpenWorkspaceFile(path)) => {
                cx.emit(CodexPaneEvent::OpenFile(path));
            }
            Err(message) => {
                self.banner_notice = Some(message.into());
                cx.notify();
            }
        }
    }
}

impl CodexPane {
    pub(super) fn new(
        workspace: PathBuf,
        git_branch: Option<SharedString>,
        bridge_server: Option<crate::services::capabilities::Server>,
        worker_access: Option<CodexAccess>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::disconnected(workspace, git_branch, window, cx);
        pane.bridge_server = if worker_access.is_some() {
            None
        } else {
            bridge_server
        };
        pane.connect(window, cx);
        if let Some(access) = worker_access {
            pane.access = access;
            pane.approval_policy = CodexApprovalPolicy::Auto;
        }
        pane.delegated = worker_access.is_some();
        if pane.delegated {
            pane.viewing_history = false;
        }
        pane
    }

    #[cfg(test)]
    pub(super) fn for_bridge_test(
        worker: CodexWorker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::disconnected("test-project".into(), None, window, cx);
        pane.demo = false;
        pane.worker = Some(worker);
        pane.connection = Connection::Ready;
        pane
    }

    #[cfg(test)]
    pub(super) fn set_starting_for_test(&mut self) {
        self.connection = Connection::Starting;
    }

    fn disconnected(
        workspace: PathBuf,
        git_branch: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Ask Codex anything…  @ files · / commands")
        });
        let subscription = cx.subscribe_in(&input, window, |v, inp, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::Change) {
                let val = inp.read(cx).value().to_string();
                v.on_composer_text_changed(&val, w, cx);
            } else if matches!(event, InputEvent::Focus) {
                v.composer_menu = None;
                cx.notify();
            }
        });
        let history_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search history…"));
        let history_subscription = cx.subscribe(&history_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            bridge_server: None,
            chat_generation: 0,
            delegated: false,
            injected_instructions: None,
            model_setup: ModelSetup::Ready,
            servers: vec![],
            capabilities: None,
            references: vec![],
            workspace,
            git_branch,
            focus_handle,
            preview_focus: cx.focus_handle(),
            image_preview: None,
            input,
            history_search,
            catalog: Catalog::default(),
            stream_scroll: ScrollHandle::new(),
            history_scroll: ScrollHandle::new(),
            menu_trigger: None,
            composer_menu: None,
            autocomplete: None,
            attachments: Vec::new(),
            paste_counter: 0,
            composer_has_text: false,
            suppress_autocomplete_once: false,
            queued: Vec::new(),
            usage: CodexUsage::default(),
            viewing_history: true,
            search_open: false,
            banner_notice: None,
            worker: None,
            events: None,
            tick_task: None,
            connection: Connection::Starting,
            error: None,
            turns: Vec::new(),
            next_turn: 0,
            restarted: false,
            active_copy: None,
            copy_gen: 0,
            copied_task: None,
            table_sorts: HashMap::new(),
            file_search_cancel: None,
            file_search_gen: 0,
            _file_search_task: None,
            demo: std::env::var_os("ZEOD_CODEX_DEMO").is_some_and(|v| v == "1"),
            access: CodexAccess::ReadOnly,
            approval_policy: if std::env::var_os("ZEOD_CODEX_DEMO").is_some_and(|v| v == "1") {
                CodexApprovalPolicy::Never
            } else {
                CodexApprovalPolicy::OnRequest
            },
            plan: Vec::new(),
            plan_explanation: None,
            subagents: Vec::new(),
            subagent_seq: 0,
            expanded_subagents: HashSet::new(),
            popover: None,
            pending_approvals: Vec::new(),
            pending_prompts: Vec::new(),
            _subscriptions: [subscription, history_subscription],
        }
    }

    pub(super) fn title(&self) -> SharedString {
        if let Some(title) = self.chat_title().filter(|t| !t.trim().is_empty()) {
            return title;
        }
        if let Some(first) = self.turns.first() {
            let trimmed = first.prompt.trim();
            if !trimmed.is_empty() {
                let mut short: String = trimmed.chars().take(36).collect();
                if trimmed.chars().count() > 36 {
                    short.push('…');
                }
                return short.into();
            }
        }
        "Codex".into()
    }

    pub(super) fn is_working(&self) -> bool {
        self.turns.last().is_some_and(|turn| {
            matches!(
                turn.status,
                Status::Working | Status::NeedsApproval | Status::NeedsInput | Status::Stopping
            )
        })
    }

    pub(super) fn needs_attention(&self) -> bool {
        !self.pending_approvals.is_empty()
            || self
                .pending_prompts
                .iter()
                .any(InteractivePrompt::is_blocking)
    }

    fn plan_counts(&self) -> (usize, usize) {
        let total = self.plan.len();
        let done = self
            .plan
            .iter()
            .filter(|e| e.status == PlanStatus::Completed)
            .count();
        (done, total)
    }

    fn active_subagent_count(&self) -> usize {
        self.subagents.iter().filter(|s| s.is_active()).count()
    }

    fn subagent_counts(&self) -> SubagentCounts {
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

    fn ordered_subagents(&self) -> Vec<&SubagentEntry> {
        let mut ordered: Vec<&SubagentEntry> = self.subagents.iter().collect();
        ordered.sort_by_key(|s| (s.status.precedence(), std::cmp::Reverse(s.updated_seq)));
        ordered
    }

    fn inherited_subagent_model_and_reasoning(&self) -> (Option<String>, Option<String>) {
        let raw_model = self
            .catalog
            .selected_model()
            .map(|m| m.label.as_str())
            .or(self.catalog.selection.model.as_deref());
        let raw_effort = self
            .catalog
            .efforts()
            .iter()
            .find(|e| Some(e.id.as_str()) == self.catalog.selection.effort.as_deref())
            .map(|e| e.label.as_str())
            .or(self.catalog.selection.effort.as_deref());
        parse_subagent_model_and_reasoning(raw_model, raw_effort)
    }

    fn apply_subagent_updates(&mut self, updates: Vec<CodexSubagentUpdate>) {
        for update in updates {
            let existing_idx = self.subagents.iter().position(|s| {
                s.id == update.id || s.conversation_id.as_deref() == Some(update.id.as_str())
            });
            if let Some(idx) = existing_idx {
                let existing = &mut self.subagents[idx];
                if let Some(role) = update.role
                    && !role.is_empty()
                    && (existing.role.starts_with("agent-") || !role.starts_with("agent-"))
                {
                    existing.role = role;
                }
                if let Some(model) = update.model {
                    existing.model = Some(model);
                    if update.reasoning.is_some() {
                        existing.reasoning = update.reasoning;
                    }
                } else if let Some(reasoning) = update.reasoning {
                    existing.reasoning = Some(reasoning);
                }
                if let Some(detail) = update.detail
                    && !detail.is_empty()
                {
                    existing.detail = detail;
                }
                if let Some(output) = update.output
                    && !output.trim().is_empty()
                {
                    existing.output = Some(output);
                }
                if existing.status != update.status {
                    let was_active = existing.status == SubagentStatus::Active;
                    existing.status = update.status;
                    if update.status == SubagentStatus::Active {
                        existing.started_at = Instant::now();
                        existing.duration_secs = None;
                    } else if was_active && existing.duration_secs.is_none() {
                        existing.duration_secs =
                            Some(existing.started_at.elapsed().as_secs().max(1));
                    }
                    self.subagent_seq = self.subagent_seq.wrapping_add(1);
                    existing.updated_seq = self.subagent_seq;
                }
            } else {
                let (model, reasoning) = if update.model.is_some() {
                    (update.model, update.reasoning)
                } else {
                    let (inh_model, inh_reasoning) = self.inherited_subagent_model_and_reasoning();
                    (inh_model, update.reasoning.or(inh_reasoning))
                };
                self.subagent_seq = self.subagent_seq.wrapping_add(1);
                let seq = self.subagent_seq;
                let finished = update.status != SubagentStatus::Active;
                self.subagents.push(SubagentEntry {
                    id: update.id.clone(),
                    launch_tool_call_id: update.id.clone(),
                    conversation_id: Some(update.id),
                    role: update.role.unwrap_or_else(|| "Subagent".into()),
                    agent_type: None,
                    model,
                    reasoning,
                    detail: update.detail.unwrap_or_default(),
                    output: update.output,
                    status: update.status,
                    started_at: Instant::now(),
                    duration_secs: finished.then_some(1),
                    replayed: false,
                    created_seq: seq,
                    updated_seq: seq,
                });
            }
        }
    }

    fn settle_turn_subagents(&mut self, completed: bool) {
        let next_status = if completed {
            SubagentStatus::Completed
        } else {
            SubagentStatus::Stopped
        };
        for sub in &mut self.subagents {
            if sub.status == SubagentStatus::Active {
                sub.status = next_status;
                if sub.duration_secs.is_none() {
                    sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                }
                self.subagent_seq = self.subagent_seq.wrapping_add(1);
                sub.updated_seq = self.subagent_seq;
            }
        }
    }

    fn toggle_popover(&mut self, kind: CodexPopover, cx: &mut Context<Self>) {
        self.composer_menu = None;
        self.autocomplete = None;
        self.popover = if self.popover == Some(kind) {
            None
        } else {
            Some(kind)
        };
        self.sync_tick_timer(cx);
        cx.notify();
    }

    fn close_popover(&mut self, cx: &mut Context<Self>) {
        if self.popover.take().is_some() {
            self.sync_tick_timer(cx);
            cx.notify();
        }
    }

    fn sync_turn_attention_status(&mut self) {
        let Some(turn) = self.turns.last_mut() else {
            return;
        };
        if !matches!(
            turn.status,
            Status::Working | Status::NeedsApproval | Status::NeedsInput
        ) {
            return;
        }
        turn.status = if !self.pending_approvals.is_empty() {
            Status::NeedsApproval
        } else if self
            .pending_prompts
            .iter()
            .any(InteractivePrompt::is_blocking)
        {
            Status::NeedsInput
        } else {
            Status::Working
        };
    }

    fn respond_approval(
        &mut self,
        idx: usize,
        decision: CodexApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        if idx >= self.pending_approvals.len() {
            return;
        }
        let req = self.pending_approvals.remove(idx);
        if let Some(worker) = &self.worker
            && let Err(err) = worker.respond_approval(req.request_id, decision)
        {
            self.banner_notice = Some(err.into());
        }
        self.sync_turn_attention_status();
        self.changed(cx);
    }

    pub(super) fn clear_session_overlays(&mut self) {
        self.chat_generation = self.chat_generation.wrapping_add(1);
        self.model_setup = ModelSetup::Ready;
        self.plan.clear();
        self.plan_explanation = None;
        self.subagents.clear();
        self.subagent_seq = 0;
        self.expanded_subagents.clear();
        self.popover = None;
        self.pending_approvals.clear();
        self.pending_prompts.clear();
    }

    pub(super) fn set_approval_policy(
        &mut self,
        policy: CodexApprovalPolicy,
        cx: &mut Context<Self>,
    ) {
        if self.demo {
            return;
        }
        self.approval_policy = policy;
        cx.notify();
    }

    pub(super) fn set_git_branch(&mut self, branch: Option<SharedString>, cx: &mut Context<Self>) {
        if self.git_branch != branch {
            self.git_branch = branch;
            cx.notify();
        }
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_preview.is_some() {
            self.preview_focus.focus(window);
            return;
        }
        if self.viewing_history && self.search_open {
            self.history_search
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn changed(&self, cx: &mut Context<Self>) {
        cx.emit(CodexPaneEvent::MetadataChanged);
        cx.notify();
    }

    fn update_composer_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if self.is_working() {
            "Queue a follow-up…"
        } else if self.turns.is_empty() {
            "Ask Codex anything…  @ files · / commands"
        } else {
            "Ask a follow-up…"
        };
        self.input
            .update(cx, |inp, cx| inp.set_placeholder(placeholder, window, cx));
    }

    fn needs_tick_timer(&self) -> bool {
        self.is_working()
            || (self.popover == Some(CodexPopover::Subagents) && self.active_subagent_count() > 0)
    }

    fn sync_tick_timer(&mut self, cx: &mut Context<Self>) {
        if !self.needs_tick_timer() {
            self.tick_task = None;
            return;
        }
        if self.tick_task.is_some() {
            return;
        }
        self.tick_task = Some(cx.spawn(async move |pane, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = pane
                    .update(cx, |v, cx| {
                        let running = v.needs_tick_timer();
                        if running {
                            cx.notify();
                        } else {
                            v.tick_task = None;
                        }
                        running
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    pub(super) fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.events = None;
        self.worker = None;
        self.tick_task = None;
        self.connection = Connection::Starting;
        self.injected_instructions = None;
        self.reset_catalog();
        self.clear_session_overlays();
        self.restarted = !self.turns.is_empty();
        self.access = CodexAccess::ReadOnly;
        self.usage = CodexUsage::default();
        self.error = None;
        self.banner_notice = None;
        let handle = window.window_handle();
        match CodexWorker::spawn(self.workspace.clone()) {
            Err(error) => {
                self.connection = Connection::Disconnected;
                self.error = Some(error.into());
            }
            Ok(worker) => {
                let servers = self.all_mcp_servers();
                if !servers.is_empty()
                    && let Err(e) = worker.set_servers(servers)
                {
                    self.banner_notice = Some(e.into());
                }
                let receiver = worker.events();
                self.events = Some(cx.spawn(async move |pane, cx| {
                    while let Ok(event) = receiver.recv().await {
                        let mut batch = vec![event];
                        while batch.len() < 32
                            && let Ok(more) = receiver.try_recv()
                        {
                            batch.push(more);
                        }
                        let keep = handle
                            .update(cx, |_, w, cx| {
                                pane.update(cx, |v, cx| {
                                    for ev in batch {
                                        v.on_event(ev, w, cx);
                                    }
                                    true
                                })
                                .unwrap_or(false)
                            })
                            .unwrap_or(false);
                        if !keep {
                            return;
                        }
                    }
                    let _ = handle.update(cx, |_, w, cx| {
                        let _ = pane.update(cx, |v, cx| {
                            if v.connection != Connection::Disconnected {
                                v.disconnect(
                                    "Codex closed its connection. Reconnect to continue.".into(),
                                    w,
                                    cx,
                                );
                            }
                        });
                    });
                }));
                self.worker = Some(worker);
            }
        }
        self.changed(cx);
    }

    fn disconnect(&mut self, error: String, window: &mut Window, cx: &mut Context<Self>) {
        self.connection = Connection::Disconnected;
        self.tick_task = None;
        self.catalog.pending = None;
        self.pending_approvals.clear();
        self.pending_prompts.clear();
        for sub in &mut self.subagents {
            if sub.status == SubagentStatus::Active {
                sub.status = SubagentStatus::Stopped;
                if sub.duration_secs.is_none() {
                    sub.duration_secs = Some(sub.started_at.elapsed().as_secs().max(1));
                }
            }
        }
        self.error = Some(error.clone().into());
        if self.is_working()
            && let Some(turn) = self.turns.last_mut()
        {
            turn.finish(Status::Failed, Some(error));
        }
        self.update_composer_placeholder(window, cx);
        self.changed(cx);
    }

    pub(super) fn on_event(
        &mut self,
        event: CodexEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let follow = self.stream_scroll.max_offset().height + self.stream_scroll.offset().y
            <= px(2.0)
            && matches!(
                event,
                CodexEvent::MessageDelta(_)
                    | CodexEvent::MessageComplete(_)
                    | CodexEvent::ProgressDelta { .. }
                    | CodexEvent::ProgressComplete { .. }
                    | CodexEvent::ReasoningDelta(_)
                    | CodexEvent::ToolStarted(_)
                    | CodexEvent::ApprovalRequested(_)
                    | CodexEvent::UserInputRequested(_)
                    | CodexEvent::ElicitationRequested(_)
            );
        let mut metadata = false;
        match event {
            CodexEvent::Ready => {
                self.connection = Connection::Ready;
                metadata = true;
                self.error = None;
            }
            CodexEvent::ThreadOpened(id) => {
                self.catalog.thread_id = Some(id);
                metadata = true;
            }
            CodexEvent::ModelsListed(models) => {
                self.apply_models(models);
                self.apply_worker_model();
                metadata = true;
            }
            CodexEvent::ModelsFailed(error) => {
                self.model_failure(error);
                self.apply_worker_model();
                metadata = true;
            }
            CodexEvent::ThreadsListed(threads) => self.apply_threads(threads),
            CodexEvent::ThreadsFailed(error) => self.threads_failure(error),
            CodexEvent::HistoryLoaded {
                entries,
                truncated,
                selection,
            } => {
                self.apply_history(entries, truncated, selection, window, cx);
                metadata = true;
            }
            CodexEvent::HistoryFailed(error) => self.history_failure(error),
            CodexEvent::ReasoningDelta(delta) => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.append_thought(&delta);
                }
            }
            CodexEvent::ProgressDelta { id, delta } => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.append_progress(&id, &delta);
                }
            }
            CodexEvent::ProgressComplete { id, text } => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.complete_progress(&id, &text);
                }
            }
            CodexEvent::PromoteAnswerToProgress => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.promote_answer_to_progress();
                }
            }
            CodexEvent::MessageDelta(delta) => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.answer.push_str(&delta);
                }
            }
            CodexEvent::MessageComplete(text) => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.answer = text;
                }
            }
            CodexEvent::PlanUpdated { explanation, steps } => {
                self.plan_explanation = explanation;
                self.plan = steps;
            }
            CodexEvent::PlanMarkdownDelta { id, delta } => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    match &mut turn.proposed_plan {
                        Some((existing_id, body)) if existing_id == &id => body.push_str(&delta),
                        slot => *slot = Some((id, delta)),
                    }
                }
            }
            CodexEvent::PlanMarkdownComplete { id, text } => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.proposed_plan = Some((id, text));
                }
            }
            CodexEvent::SubagentsUpdated(updates) => {
                self.apply_subagent_updates(updates);
                self.sync_tick_timer(cx);
            }
            CodexEvent::QuickQuestions(questions) => {
                self.pending_prompts.retain(InteractivePrompt::is_blocking);
                let parsed: Vec<UserInputQuestion> = questions
                    .into_iter()
                    .enumerate()
                    .map(|(qi, q)| UserInputQuestion {
                        id: format!("qq-{qi}"),
                        header: q.header,
                        question: q.title,
                        options: q.options,
                        allow_other: true,
                        is_secret: false,
                    })
                    .collect();
                if !parsed.is_empty() {
                    let req = UserInputRequest {
                        request_id: serde_json::Value::Null,
                        item_id: String::new(),
                        questions: parsed,
                    };
                    let state = UserInputPromptState::from_request(req, window, cx);
                    self.pending_prompts
                        .push(InteractivePrompt::QuickQuestions(state));
                }
            }
            CodexEvent::ToolStarted(info) => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.upsert_tool(info, ToolStatus::Running);
                    metadata = self.delegated;
                }
            }
            CodexEvent::ToolOutputDelta { id, delta } => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.append_tool_output(&id, &delta);
                }
            }
            CodexEvent::ToolFinished { info, failed } => {
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    let status = if failed {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Complete
                    };
                    turn.upsert_tool(info, status);
                    metadata = self.delegated;
                }
            }
            CodexEvent::ApprovalRequested(req) => {
                self.pending_approvals.push(req);
                self.sync_turn_attention_status();
                metadata = true;
            }
            CodexEvent::UserInputRequested(req) => {
                let state = UserInputPromptState::from_request(req, window, cx);
                self.pending_prompts
                    .push(InteractivePrompt::UserInput(state));
                self.sync_turn_attention_status();
                metadata = true;
            }
            CodexEvent::ElicitationRequested(req) => {
                let state = ElicitationPromptState::from_request(req, window, cx);
                self.pending_prompts
                    .push(InteractivePrompt::Elicitation(state));
                self.sync_turn_attention_status();
                metadata = true;
            }
            CodexEvent::ServerRequestResolved(req_id) => {
                self.pending_approvals.retain(|r| r.request_id != req_id);
                self.pending_prompts.retain(|p| p.request_id() != &req_id);
                self.sync_turn_attention_status();
                metadata = true;
            }
            CodexEvent::UsageUpdated(usage) => {
                self.usage = usage;
            }
            CodexEvent::TurnFinished(status) => {
                self.pending_approvals.clear();
                self.pending_prompts.retain(|prompt| !prompt.is_blocking());
                let completed = matches!(status, CodexTurnStatus::Completed);
                let (turn_status, err_msg) = match status {
                    CodexTurnStatus::Completed => (Status::Complete, None),
                    CodexTurnStatus::Cancelled => (Status::Stopped, None),
                    CodexTurnStatus::Failed(error) => {
                        self.error = Some(error.clone().into());
                        (Status::Failed, Some(error))
                    }
                };
                if self.is_working()
                    && let Some(turn) = self.turns.last_mut()
                {
                    turn.finish(turn_status, err_msg);
                }
                self.settle_turn_subagents(completed);
                self.sync_tick_timer(cx);
                self.refresh_history();
                if completed && !self.queued.is_empty() {
                    let next = self.queued.remove(0);
                    self.dispatch_prompt(next.text, next.attachments, next.references, window, cx);
                } else {
                    self.update_composer_placeholder(window, cx);
                }
                metadata = true;
            }
            CodexEvent::Error(error) => {
                if let Some(turn) = self.turns.last_mut()
                    && turn.status == Status::Stopping
                {
                    turn.status = Status::Working;
                }
                self.banner_notice = Some(error.into());
            }
            CodexEvent::Exited(error) => {
                self.disconnect(error, window, cx);
                return;
            }
        }
        if follow {
            self.stream_scroll.scroll_to_bottom();
        }
        if metadata {
            self.changed(cx);
        } else {
            cx.notify();
        }
    }

    fn all_mcp_servers(&self) -> Vec<crate::services::capabilities::Server> {
        let mut servers =
            Vec::with_capacity(self.servers.len() + usize::from(self.bridge_server.is_some()));
        if let Some(bridge) = &self.bridge_server {
            servers.push(bridge.clone());
        }
        servers.extend(
            self.servers
                .iter()
                .filter(|s| s.name != crate::services::agent_bridge::BRIDGE_SERVER_NAME)
                .cloned(),
        );
        servers
    }

    pub(super) fn bridge_generation(&self) -> u64 {
        self.chat_generation
    }

    pub(super) fn bridge_selection(&self) -> (Option<&str>, Option<&str>) {
        let selected = &self.catalog.selection;
        (selected.model.as_deref(), selected.effort.as_deref())
    }

    pub(super) fn bridge_models(&self) -> serde_json::Value {
        use serde_json::json;
        if !matches!(self.catalog.models_state, catalog::LoadState::Ready) {
            return json!([]);
        }
        self.catalog
            .models
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "label": m.label,
                    "default": m.is_default,
                    "default_reasoning_effort": m.default_effort,
                    "reasoning_efforts": m.efforts.iter().map(|e| &e.id).collect::<Vec<_>>(),
                })
            })
            .collect()
    }

    pub(super) fn bridge_pick(&mut self, choice: WorkerModel, cx: &mut Context<Self>) {
        self.model_setup = ModelSetup::Pending(choice);
        self.apply_worker_model();
        cx.notify();
    }

    fn apply_worker_model(&mut self) {
        let ModelSetup::Pending(choice) = &self.model_setup else {
            return;
        };
        match self.catalog.models_state {
            catalog::LoadState::Loading => return,
            catalog::LoadState::Failed(_) => {
                self.model_setup = ModelSetup::Failed("Codex could not load its model list.");
                return;
            }
            catalog::LoadState::Ready => {}
        }
        let id = choice
            .model
            .as_ref()
            .or(self.catalog.selection.model.as_ref());
        let Some(model) = self.catalog.models.iter().find(|m| Some(&m.id) == id) else {
            self.model_setup = ModelSetup::Failed("Choose a model ID from list_agent_models.");
            return;
        };
        if let Some(effort) = &choice.effort
            && !model.efforts.iter().any(|e| e.id == *effort)
        {
            self.model_setup = ModelSetup::Failed("Unsupported reasoning_effort for this model.");
            return;
        }
        if choice.model.is_some() {
            self.catalog.select_model(choice.model.clone());
        }
        if choice.effort.is_some() {
            self.catalog.selection.effort = choice.effort.clone();
        }
        self.model_setup = ModelSetup::Ready;
    }

    pub(super) fn bridge_status(&self) -> AgentStatus {
        if self.demo || self.connection == Connection::Disconnected {
            return AgentStatus::Offline;
        }
        if self.connection == Connection::Starting
            || matches!(self.model_setup, ModelSetup::Pending(_))
            || (self.delegated && matches!(self.catalog.models_state, catalog::LoadState::Loading))
        {
            return AgentStatus::Starting;
        }
        if self.worker.is_none() || self.catalog.pending.is_some() || !self.catalog.can_send() {
            return AgentStatus::Offline;
        }
        if self.needs_attention() {
            return AgentStatus::NeedsInput;
        }
        if self.is_working() || !self.queued.is_empty() {
            return AgentStatus::Working;
        }
        AgentStatus::Idle
    }

    pub(super) fn bridge_send(
        &mut self,
        message: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<u64, &'static str> {
        if let ModelSetup::Failed(reason) = self.model_setup {
            return Err(reason);
        }
        if self.bridge_status() != AgentStatus::Idle {
            return Err("Codex tab is not idle.");
        }
        self.dispatch_prompt(message, vec![], vec![], w, cx);
        self.is_working()
            .then_some(self.next_turn)
            .ok_or("Could not send message to Codex.")
    }

    pub(super) fn bridge_active_turn_id(&self) -> Option<u64> {
        self.is_working()
            .then(|| self.turns.last().map(|t| t.id))
            .flatten()
    }

    pub(super) fn conversation_id(&self) -> Option<&str> {
        self.catalog.thread_id.as_deref()
    }

    pub(super) fn overlay_open(&self) -> bool {
        self.popover.is_some()
            || self.composer_menu.is_some()
            || self.autocomplete.is_some()
            || self.image_preview.is_some()
            || self.capabilities.is_some()
    }

    pub(super) fn worker_summary(&self) -> Option<(TurnState, Option<String>)> {
        self.turns.last().map(Self::turn_summary)
    }

    fn turn_summary(turn: &Turn) -> (TurnState, Option<String>) {
        let state = match turn.status {
            Status::Working | Status::Stopping => TurnState::Working,
            Status::NeedsApproval | Status::NeedsInput => TurnState::NeedsInput,
            Status::Complete => TurnState::Completed,
            Status::Stopped => TurnState::Stopped,
            Status::Failed => TurnState::Failed,
        };
        let activity = turn
            .tools
            .iter()
            .rev()
            .find(|tool| tool.status == ToolStatus::Running)
            .map(|tool| {
                format!(
                    "{} {}",
                    tool.verb(),
                    tool.title.chars().take(96).collect::<String>()
                )
            });
        (state, activity)
    }

    fn turn_snapshot(turn: &Turn) -> TurnSnapshot {
        let status = match turn.status {
            Status::Working | Status::Stopping => TurnState::Working,
            Status::NeedsApproval | Status::NeedsInput => TurnState::NeedsInput,
            Status::Complete => TurnState::Completed,
            Status::Stopped => TurnState::Stopped,
            Status::Failed => TurnState::Failed,
        };
        TurnSnapshot {
            id: turn.id,
            status,
            prompt: turn.prompt.to_string(),
            reply: turn.answer.clone(),
            error: turn.error.as_ref().map(|e| e.to_string()),
        }
    }

    pub(super) fn bridge_turn(&self, turn_id: u64) -> Option<TurnSnapshot> {
        self.turns
            .iter()
            .find(|t| t.id == turn_id)
            .map(Self::turn_snapshot)
    }

    pub(super) fn bridge_last_turn(&self) -> Option<TurnSnapshot> {
        self.turns.last().map(Self::turn_snapshot)
    }

    pub(super) fn bridge_recent_turns(&self, limit: usize) -> Vec<TurnSnapshot> {
        let start = self.turns.len().saturating_sub(limit);
        self.turns[start..]
            .iter()
            .map(Self::turn_snapshot)
            .collect()
    }

    pub(super) fn bridge_turn_count(&self) -> usize {
        self.turns.len()
    }

    pub(super) fn bridge_stop(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_working() {
            return false;
        }
        self.interrupt(cx);
        true
    }
    fn open_capabilities(
        &mut self,
        page: crate::services::capabilities::Page,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::capabilities::{Choice, Sheet};
        use crate::services::capabilities::{Action, Provider, Source};
        self.composer_menu = None;
        self.autocomplete = None;
        if self.demo {
            self.banner_notice = Some("Capabilities are unavailable in the offline demo.".into());
            cx.notify();
            return;
        }
        let source = Source {
            servers: self.servers.clone(),
            provider: Provider::Codex,
            cwd: self.workspace.clone(),
            in_pane: true,
            client: self.worker.as_ref().map(CodexWorker::catalog),
            commands: vec![],
        };
        let sheet = cx.new(|cx| Sheet::new(source, page, w, cx));
        let sub = cx.subscribe_in(&sheet, w, |v, _, choice: &Choice, w, cx| {
            v.capabilities = None;
            match choice {
                Choice::Use(action @ (Action::PaneServer(..) | Action::Forget(_))) => {
                    let mut servers = v.servers.clone();
                    if let Action::PaneServer(name, target) = action {
                        if let Ok(server) =
                            crate::services::capabilities::Server::parse(name, target)
                        {
                            servers.retain(|s| s.name != *name);
                            servers.push(server);
                        }
                    } else if let Action::Forget(name) = action {
                        servers.retain(|s| s.name != *name);
                    }
                    let prev = std::mem::replace(&mut v.servers, servers);
                    let combined = v.all_mcp_servers();
                    if let Some(worker) = &v.worker
                        && let Err(e) = worker.set_servers(combined)
                    {
                        v.servers = prev;
                        v.banner_notice = Some(e.into());
                        cx.notify();
                        return;
                    }
                    v.banner_notice =
                        Some("MCP changes apply when you start or resume a chat.".into());
                }
                Choice::Use(Action::Insert(token, reference)) => {
                    let draft = v.input.read(cx).value().to_string();
                    if let Some(item) = reference {
                        v.references.retain(|(t, _)| t != token);
                        v.references.push((token.clone(), item.clone()));
                    }
                    let next = if draft.is_empty() || draft.ends_with(char::is_whitespace) {
                        format!("{draft}{token} ")
                    } else {
                        format!("{draft} {token} ")
                    };
                    v.suppress_autocomplete_once = true;
                    v.input.update(cx, |i, cx| i.set_value(next, w, cx));
                }

                _ => {}
            }
            v.focus(w, cx);
            cx.notify();
        });
        sheet.update(cx, |v, cx| v.focus(w, cx));
        self.capabilities = Some((sheet, sub));
        cx.notify();
    }
    pub(super) fn submit_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() && self.attachments.is_empty() {
            return;
        }
        match trimmed.as_str() {
            "/tools" => {
                self.input.update(cx, |i, cx| i.set_value("", window, cx));
                self.open_capabilities(crate::services::capabilities::Page::Mcp, window, cx);
                return;
            }
            "/new" => {
                self.input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.new_chat(window, cx);
                return;
            }
            "/history" => {
                self.input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.open_history_view(cx);
                return;
            }
            "/access" => {
                self.input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.change_access(window, cx);
                return;
            }
            "/refresh" => {
                self.input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.refresh_models(cx);
                self.refresh_history();
                self.banner_notice = Some("Refreshed Codex models and project history.".into());
                cx.notify();
                return;
            }
            _ => {}
        }

        if !self.is_working()
            && (self.connection != Connection::Ready
                || self.worker.is_none()
                || self.catalog.pending.is_some()
                || !self.catalog.can_send())
        {
            self.banner_notice = Some("Codex is not ready yet. Your draft is still here.".into());
            cx.notify();
            return;
        }

        let references = self
            .references
            .drain(..)
            .filter(|(t, _)| trimmed.split_whitespace().any(|part| part == t))
            .map(|(_, item)| item)
            .collect();
        let attachments = std::mem::take(&mut self.attachments);
        self.suppress_autocomplete_once = true;
        self.input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.composer_has_text = false;
        self.autocomplete = None;
        self.composer_menu = None;

        if self.is_working() {
            self.queued.push(QueuedPrompt {
                references,
                text: trimmed,
                attachments,
            });
            cx.notify();
            return;
        }
        self.dispatch_prompt(trimmed, attachments, references, window, cx);
    }

    fn dispatch_prompt(
        &mut self,
        raw_text: String,
        attachments: Vec<ContextAttachment>,
        references: Vec<serde_json::Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(worker) = &self.worker else {
            self.banner_notice = Some("Codex CLI is disconnected.".into());
            cx.notify();
            return;
        };

        let mut prompt_text = raw_text.trim().to_owned();
        let mut extra_mentions = Vec::new();
        let mut images = Vec::new();
        for att in &attachments {
            match att {
                ContextAttachment::File { relative, .. } => {
                    let mention = format!("@{relative}");
                    if !prompt_text.contains(&mention) {
                        extra_mentions.push(mention);
                    }
                }
                ContextAttachment::Image { path, image, .. } => {
                    let base64_data = if path.is_some() {
                        String::new()
                    } else {
                        context::encode_base64(&image.bytes)
                    };
                    images.push(CodexImageInput {
                        path: path.clone(),
                        mime_type: image.format.mime_type().into(),
                        base64_data,
                    });
                }
            }
        }
        if !extra_mentions.is_empty() {
            let prefix = extra_mentions.join(" ");
            prompt_text = if prompt_text.is_empty() {
                prefix
            } else {
                format!("{prefix}\n\n{prompt_text}")
            };
        }

        let composed_instructions =
            crate::services::agent_instructions::AgentInstructions::global(cx)
                .compose_for_workspace(&self.workspace);
        let wire_prompt = match composed_instructions.as_deref() {
            Some(composed) if self.injected_instructions.as_deref() != Some(composed) => {
                let envelope =
                    crate::services::agent_instructions::format_prompt_envelope(composed);
                if prompt_text.is_empty() {
                    envelope
                } else {
                    format!("{envelope}\n\n{prompt_text}")
                }
            }
            _ => prompt_text.clone(),
        };

        if let Err(error) = worker.send_prompt(
            wire_prompt,
            images,
            references,
            self.access,
            self.approval_policy,
            self.catalog.selection.clone(),
        ) {
            self.banner_notice = Some(error.into());
            cx.notify();
            return;
        }
        if composed_instructions.is_some() {
            self.injected_instructions = composed_instructions;
        }

        self.error = None;
        self.banner_notice = None;
        self.pending_prompts.retain(InteractivePrompt::is_blocking);
        self.viewing_history = false;
        self.search_open = false;
        self.next_turn += 1;
        let turn_id = self.next_turn;
        let new_conn = std::mem::take(&mut self.restarted);
        self.turns.push(Turn::new(
            turn_id,
            raw_text,
            attachments,
            new_conn,
            Status::Working,
        ));
        self.update_composer_placeholder(window, cx);
        self.sync_tick_timer(cx);
        self.stream_scroll.scroll_to_bottom();
        self.changed(cx);
    }

    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) {
        let Some(turn) = self.turns.last_mut().filter(|turn| {
            matches!(
                turn.status,
                Status::Working | Status::NeedsApproval | Status::NeedsInput
            )
        }) else {
            return;
        };
        let Some(worker) = &self.worker else { return };
        self.pending_approvals.clear();
        self.pending_prompts.clear();
        match worker.interrupt() {
            Ok(()) => turn.status = Status::Stopping,
            Err(error) => self.banner_notice = Some(error.into()),
        }
        self.changed(cx);
    }

    pub(super) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_working()
            || self.connection != Connection::Ready
            || self.catalog.pending.is_some()
        {
            return;
        }
        let Some(worker) = &self.worker else { return };
        if let Err(error) = worker.new_thread() {
            self.banner_notice = Some(error.into());
            cx.notify();
            return;
        }
        self.image_preview = None;
        self.injected_instructions = None;
        self.turns.clear();
        self.queued.clear();
        self.references.clear();
        self.table_sorts.clear();
        self.clear_session_overlays();
        self.new_history_state();
        self.viewing_history = false;
        self.search_open = false;
        self.restarted = false;
        self.access = CodexAccess::ReadOnly;
        self.usage = CodexUsage::default();
        self.error = None;
        self.banner_notice = None;
        self.active_copy = None;
        self.composer_menu = None;
        self.autocomplete = None;
        self.update_composer_placeholder(window, cx);
        self.focus(window, cx);
        self.changed(cx);
    }

    pub(super) fn open_history_view(&mut self, cx: &mut Context<Self>) {
        if self.is_working() || self.catalog.pending.is_some() {
            return;
        }
        self.viewing_history = true;
        self.popover = None;
        self.composer_menu = None;
        self.autocomplete = None;
        self.sync_tick_timer(cx);
        self.refresh_history();
        cx.notify();
    }

    pub(super) fn can_change_access(&self) -> bool {
        !self.demo
            && self.connection == Connection::Ready
            && self.turns.is_empty()
            && !self.catalog.resumed
            && self.catalog.pending.is_none()
    }

    pub(super) fn set_access(
        &mut self,
        target: CodexAccess,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_change_access() || self.access == target {
            return;
        }
        if target == CodexAccess::ReadOnly {
            self.access = CodexAccess::ReadOnly;
            cx.notify();
            return;
        }
        self.confirm_workspace_write(window, cx);
    }

    pub(super) fn change_access(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change_access() {
            self.banner_notice = Some("Start a new chat to change Codex access.".into());
            cx.notify();
            return;
        }
        if self.access == CodexAccess::WorkspaceWrite {
            self.access = CodexAccess::ReadOnly;
            cx.notify();
        } else {
            self.confirm_workspace_write(window, cx);
        }
    }

    fn confirm_workspace_write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "Allow Codex to edit this workspace?",
            Some("Edits are enabled for this chat only. Elevated operations and network requests will follow your approval policy."),
            &["Keep read-only", "Allow edits"],
            cx,
        );
        cx.spawn(async move |pane, cx| {
            if answer.await.ok() == Some(1) {
                let _ = pane.update(cx, |pane, cx| {
                    if pane.can_change_access() {
                        pane.access = CodexAccess::WorkspaceWrite;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn copy_text(&mut self, target: CopyTarget, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copy_gen = self.copy_gen.wrapping_add(1);
        let gen_id = self.copy_gen;
        self.active_copy = Some(target);
        self.copied_task = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = pane.update(cx, |pane, cx| {
                if pane.copy_gen == gen_id {
                    pane.active_copy = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn toggle_composer_menu(&mut self, menu: ComposerMenu, cx: &mut Context<Self>) {
        self.popover = None;
        self.sync_tick_timer(cx);
        self.composer_menu = if self.composer_menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        self.autocomplete = None;
        cx.notify();
    }

    pub(super) fn try_paste_clipboard_image(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(paths) = clipboard::copied_image_files() {
            self.load_attachments(paths, cx);
            return true;
        }
        let Some(img) = clipboard::paste_image(cx) else {
            return false;
        };
        self.paste_counter += 1;
        match context::image_from_clipboard(img, self.paste_counter) {
            Ok(att) => {
                self.attachments.push(att);
                self.banner_notice = None;
                self.autocomplete = None;
            }
            Err(e) => {
                self.banner_notice = Some(e.into());
            }
        }
        true
    }

    pub(super) fn pick_context_files(
        &mut self,
        images_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = if images_only {
            "Attach image"
        } else {
            "Attach file"
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(prompt.into()),
        });
        let workspace = self.workspace.clone();
        let bg = cx.background_executor().clone();
        let handle = window.window_handle();
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let loaded = bg
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|p| {
                            if images_only {
                                context::load_image_attachment(&p)
                            } else {
                                context::load_file_attachment(&workspace, &p)
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = handle.update(cx, |_, _, cx| {
                let _ = view.update(cx, |v, cx| v.apply_loaded_attachments(loaded, cx));
            });
        })
        .detach();
    }

    fn handle_dropped_paths(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.load_attachments(paths.paths().to_vec(), cx);
    }

    fn load_attachments(&mut self, list: Vec<PathBuf>, cx: &mut Context<Self>) {
        if list.is_empty() {
            return;
        }
        let workspace = self.workspace.clone();
        let bg = cx.background_executor().clone();
        cx.spawn(async move |view, cx| {
            let loaded = bg
                .spawn(async move {
                    list.into_iter()
                        .map(|p| context::load_file_attachment(&workspace, &p))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = view.update(cx, |v, cx| v.apply_loaded_attachments(loaded, cx));
        })
        .detach();
    }

    fn apply_loaded_attachments(
        &mut self,
        results: Vec<Result<ContextAttachment, String>>,
        cx: &mut Context<Self>,
    ) {
        let mut last_err = None;
        for res in results {
            match res {
                Ok(att) => {
                    if !self.attachments.contains(&att) {
                        self.attachments.push(att);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(err) = last_err {
            self.banner_notice = Some(err.into());
        }
        cx.notify();
    }

    fn on_composer_text_changed(
        &mut self,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer_menu = None;
        self.composer_has_text = !text.trim().is_empty();
        if self.suppress_autocomplete_once {
            self.suppress_autocomplete_once = false;
            self.autocomplete = None;
            cx.notify();
            return;
        }
        if text == "$" || text == "@apps" {
            let page = if text == "$" {
                crate::services::capabilities::Page::Skills
            } else {
                crate::services::capabilities::Page::Apps
            };
            self.input.update(cx, |i, cx| i.set_value("", _window, cx));
            self.open_capabilities(page, _window, cx);
            return;
        }
        match detect_autocomplete_trigger(text) {
            Some(('@', start, query)) => self.trigger_file_search(start, query, cx),
            Some(('/', _, query)) => {
                let selected = match &self.autocomplete {
                    Some(AutocompleteState::Commands { selected, .. }) => *selected,
                    _ => 0,
                };
                let max_idx = composer::filtered_commands(&query).len().saturating_sub(1);
                self.autocomplete = Some(AutocompleteState::Commands {
                    query,
                    selected: selected.min(max_idx),
                });
            }
            _ => {
                self.autocomplete = None;
            }
        }
        cx.notify();
    }

    fn trigger_file_search(&mut self, start: usize, query: String, cx: &mut Context<Self>) {
        if let Some(prev) = self.file_search_cancel.take() {
            prev.store(true, Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.file_search_cancel = Some(Arc::clone(&cancel));
        self.file_search_gen = self.file_search_gen.wrapping_add(1);
        let gen_id = self.file_search_gen;
        let existing = match &self.autocomplete {
            Some(AutocompleteState::Files { results, .. }) => results.clone(),
            _ => Vec::new(),
        };
        self.autocomplete = Some(AutocompleteState::Files {
            trigger_start: start,
            results: existing,
            selected: 0,
            loading: true,
        });
        let root = self.workspace.clone();
        let work = cx
            .background_executor()
            .spawn(async move { context::search_workspace_files(&root, &query, 8, &cancel) });
        self._file_search_task = Some(cx.spawn(async move |view, cx| {
            let results = work.await;
            let _ = view.update(cx, |v, cx| {
                if v.file_search_gen != gen_id {
                    return;
                }
                if let Some(AutocompleteState::Files {
                    results: slot,
                    selected,
                    loading,
                    ..
                }) = &mut v.autocomplete
                {
                    *slot = results;
                    *selected = 0;
                    *loading = false;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn accept_selected_autocomplete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ac) = self.autocomplete.clone() else {
            return;
        };
        match ac {
            AutocompleteState::Files { selected, .. } => {
                self.accept_file_candidate(selected, window, cx);
            }
            AutocompleteState::Commands {
                query, selected, ..
            } => {
                let matches = composer::filtered_commands(&query);
                if let Some((name, _)) = matches.get(selected) {
                    self.accept_command_candidate(name, window, cx);
                }
            }
        }
    }

    pub(super) fn accept_file_candidate(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(AutocompleteState::Files {
            trigger_start,
            results,
            ..
        }) = self.autocomplete.take()
        else {
            return;
        };
        let Some(cand) = results.into_iter().nth(index) else {
            return;
        };
        let current = self.input.read(cx).value().to_string();
        let prefix = current.get(..trigger_start).unwrap_or("");
        let next = format!("{prefix}@{} ", cand.relative);
        self.suppress_autocomplete_once = true;
        self.input
            .update(cx, |inp, cx| inp.set_value(next, window, cx));
        if let Ok(att) = context::load_file_attachment(&self.workspace, &cand.path)
            && !self.attachments.contains(&att)
        {
            self.attachments.push(att);
        }
        cx.notify();
    }

    pub(super) fn accept_command_candidate(
        &mut self,
        command_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.autocomplete = None;
        self.input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.composer_has_text = false;
        match command_name {
            "tools" => {
                self.open_capabilities(crate::services::capabilities::Page::Mcp, window, cx);
            }
            "new" => self.new_chat(window, cx),
            "history" => self.open_history_view(cx),
            "access" => self.change_access(window, cx),
            "refresh" => {
                self.refresh_models(cx);
                self.refresh_history();
                self.banner_notice = Some("Refreshed Codex models and project history.".into());
                cx.notify();
            }
            _ => {}
        }
    }

    fn open_workspace_path(&self, rel: &str, cx: &mut Context<Self>) {
        let p = PathBuf::from(rel);
        let target = if p.is_absolute() {
            p
        } else {
            self.workspace.join(rel)
        };
        cx.emit(CodexPaneEvent::OpenFile(target));
    }

    fn on_pane_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        if !self.delegated
            && m.control
            && !m.shift
            && !m.alt
            && !m.platform
            && e.keystroke.key == "k"
        {
            self.viewing_history = true;
            self.search_open = true;
            self.composer_menu = None;
            self.autocomplete = None;
            self.refresh_history();
            self.history_search
                .update(cx, |inp, cx| inp.focus(window, cx));
            cx.stop_propagation();
            cx.notify();
        } else if e.keystroke.key == "escape" {
            if self.popover.take().is_some()
                || self.composer_menu.take().is_some()
                || self.autocomplete.take().is_some()
            {
                self.sync_tick_timer(cx);
                cx.stop_propagation();
                cx.notify();
            } else if self.pending_prompts.iter().any(|p| !p.is_blocking()) {
                self.pending_prompts.retain(InteractivePrompt::is_blocking);
                cx.stop_propagation();
                cx.notify();
            } else if self.viewing_history && self.search_open {
                self.search_open = false;
                self.history_search
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
            } else if self.is_working() {
                self.interrupt(cx);
                cx.stop_propagation();
            }
        }
    }

    pub(super) fn render_connection_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let error = self.error.clone()?;
        let show_reconnect = self.connection == Connection::Disconnected
            || (!self.is_working() && error.contains("codex login"));
        let title = if self.connection == Connection::Disconnected {
            "Codex CLI unavailable"
        } else {
            "Codex error"
        };
        Some(
            div()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::error_wash())
                .border_1()
                .border_color(theme::error())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(13.0))
                                .text_color(theme::error())
                                .child(title),
                        )
                        .child(detail_text(error)),
                )
                .when(show_reconnect, |card| {
                    card.child(
                        button(
                            "codex-reconnect",
                            "Reconnect",
                            ButtonVariant::Secondary,
                            28.0,
                            12.0,
                            true,
                        )
                        .on_click(cx.listener(|v, _, w, cx| v.connect(w, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_conversation_header(&self, cx: &mut Context<Self>) -> Div {
        let has_turns = !self.turns.is_empty();
        let can_history = self.connection == Connection::Ready
            && !self.is_working()
            && self.catalog.pending.is_none();
        let can_new = can_history && (has_turns || self.catalog.resumed);
        let title: SharedString = if has_turns || self.chat_title().is_some() {
            self.title()
        } else {
            "New chat".into()
        };
        let status_pill = if self.demo {
            Some(("Offline demo", theme::focus()))
        } else {
            match self.connection {
                Connection::Starting => Some(("Starting…", theme::modified())),
                Connection::Disconnected => Some(("Offline", theme::ash())),
                Connection::Ready => None,
            }
        };
        let (done, total) = self.plan_counts();
        let sub_counts = self.subagent_counts();
        let tasks_open = self.popover == Some(CodexPopover::Tasks);
        let subs_open = self.popover == Some(CodexPopover::Subagents);

        div()
            .w_full()
            .h(px(44.0))
            .px(px(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(868.0))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                header_action_btn(
                                    "codex-hdr-back",
                                    "icons/chevron-left.svg",
                                    "Back",
                                    can_history,
                                    cx.listener(|v, _, _, cx| v.open_history_view(cx)),
                                )
                                .debug_selector(|| "codex-hdr-back".into())
                                .tooltip(text_tooltip("Back to conversations")),
                            )
                            .child(
                                div()
                                    .w(px(1.0))
                                    .h(px(14.0))
                                    .flex_shrink_0()
                                    .bg(theme::tint(theme::edge(), 0.7)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(px(13.5))
                                    .text_color(if has_turns {
                                        theme::bone()
                                    } else {
                                        theme::ash()
                                    })
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when_some(status_pill, |row, (label, color)| {
                                row.child(status_badge(label, color))
                            })
                            .when(has_turns || self.catalog.resumed, |row| {
                                row.child(
                                    header_action_btn(
                                        "codex-hdr-new",
                                        "icons/plus.svg",
                                        "New chat",
                                        can_new,
                                        cx.listener(|v, _, w, cx| v.new_chat(w, cx)),
                                    )
                                    .debug_selector(|| "codex-hdr-new".into())
                                    .tooltip(text_tooltip("Start a fresh conversation")),
                                )
                            }),
                    ),
            )
            .when(total > 0 || sub_counts.total > 0, |hdr| {
                hdr.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(total > 0, |row| {
                            row.child(
                                agent_ui::rail_pill(
                                    "codex-pill-tasks",
                                    "icons/checklist.svg",
                                    format!("Tasks {done}/{total}"),
                                    tasks_open,
                                    done < total,
                                    None,
                                    cx.listener(|v, _, _, cx| {
                                        v.toggle_popover(CodexPopover::Tasks, cx);
                                    }),
                                )
                                .debug_selector(|| "codex-pill-tasks".into()),
                            )
                        })
                        .when(sub_counts.total > 0, |row| {
                            let (sub_label, status_dot) = agent_ui::subagents_pill_meta(sub_counts);
                            row.child(
                                agent_ui::rail_pill(
                                    "codex-pill-subagents",
                                    "icons/agent-nodes.svg",
                                    sub_label,
                                    subs_open,
                                    sub_counts.active > 0,
                                    status_dot,
                                    cx.listener(|v, _, _, cx| {
                                        v.toggle_popover(CodexPopover::Subagents, cx);
                                    }),
                                )
                                .debug_selector(|| "codex-pill-subagents".into())
                                .tooltip(text_tooltip(sub_counts.summary_text())),
                            )
                        }),
                )
            })
    }

    fn render_right_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kind = self.popover?;
        let card: AnyElement = match kind {
            CodexPopover::Tasks => agent_ui::render_tasks_popover(
                "codex",
                &self.plan,
                self.plan_explanation.as_deref(),
                cx.listener(|v, _, _, cx| v.close_popover(cx)),
            )
            .into_any_element(),
            CodexPopover::Subagents => {
                let counts = self.subagent_counts();
                let ordered = self.ordered_subagents();
                agent_ui::render_subagents_popover(
                    "codex",
                    counts,
                    &ordered,
                    &self.expanded_subagents,
                    cx.listener(|v, _, _, cx| v.close_popover(cx)),
                    |v, id, cx| {
                        if !v.expanded_subagents.remove(&id) {
                            v.expanded_subagents.insert(id);
                        }
                        cx.notify();
                    },
                    cx,
                )
                .into_any_element()
            }
        };
        Some(
            div()
                .id("codex-popover-backdrop")
                .absolute()
                .top(px(44.0))
                .left_0()
                .right_0()
                .bottom_0()
                .pt(px(6.0))
                .pb(px(16.0))
                .px(px(12.0))
                .flex()
                .flex_col()
                .items_end()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _, _, cx| v.close_popover(cx)),
                )
                .child(card)
                .into_any_element(),
        )
    }

    fn render_stream(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let scrolled_up = !self.turns.is_empty()
            && self.stream_scroll.max_offset().height + self.stream_scroll.offset().y > px(120.0);

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .min_w_0()
            .relative()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("codex-stream")
                    .debug_selector(|| "codex-stream".into())
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .whitespace_normal()
                    .track_scroll(&self.stream_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .px(px(24.0))
                    .py(px(14.0))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .debug_selector(|| "codex-stream-content".into())
                                    .w(px(820.0))
                                    .min_w_0()
                                    .pb(px(20.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(28.0))
                                    .when_some(self.render_connection_card(cx), |col, card| {
                                        col.child(card)
                                    })
                                    .when_some(self.history_notice(), |col, notice| {
                                        col.child(
                                            detail_text(notice)
                                                .text_color(theme::git_ignored()),
                                        )
                                    })
                                    .when(self.turns.is_empty(), |col| {
                                        let (headline, detail) = match self.connection {
                                            Connection::Starting => (
                                                "Starting Codex…",
                                                "Opening a local connection to the Codex CLI.",
                                            ),
                                            Connection::Disconnected => (
                                                "Connect Codex",
                                                "Use the Codex CLI installed on this computer.",
                                            ),
                                            Connection::Ready => (
                                                "Start a new conversation",
                                                "Reference files with @, run / commands, or paste images with Ctrl+V.",
                                            ),
                                        };
                                        col.child(
                                            div()
                                                .py(px(72.0))
                                                .flex()
                                                .flex_col()
                                                .items_center()
                                                .gap(px(10.0))
                                                .child(icon_svg(ICON, 24.0, theme::focus()))
                                                .child(
                                                    div()
                                                        .font_family(chrome::HEADING_FONT)
                                                        .text_size(px(26.0))
                                                        .line_height(px(30.0))
                                                        .text_color(theme::bone())
                                                        .child(headline),
                                                )
                                                .child(
                                                    detail_text(detail)
                                                        .text_color(theme::git_ignored()),
                                                ),
                                        )
                                    })
                                    .children(self.turns.iter().enumerate().map(|(idx, turn)| {
                                        self.render_turn(idx, turn, window, cx)
                                    }))
                                    .children(self.pending_approvals.iter().enumerate().map(
                                        |(idx, req)| self.render_approval_card(idx, req, cx),
                                    ))
                                    .when(!self.queued.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .p(px(10.0))
                                                .rounded(px(8.0))
                                                .bg(theme::floor())
                                                .border_1()
                                                .border_color(theme::edge_soft())
                                                .flex()
                                                .flex_col()
                                                .gap(px(4.0))
                                                .child(detail_text(format!(
                                                    "Queued follow-ups ({})",
                                                    self.queued.len()
                                                )))
                                                .children(self.queued.iter().enumerate().map(
                                                    |(qi, q)| {
                                                        let label = if q.text.is_empty() {
                                                            format!(
                                                                "{} attachment(s)",
                                                                q.attachments.len()
                                                            )
                                                        } else {
                                                            q.text.clone()
                                                        };
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap(px(8.0))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .text_size(px(12.5))
                                                                    .text_color(theme::bone())
                                                                    .child(label),
                                                            )
                                                            .child(
                                                                icon_button(
                                                                    ("codex-q-rm", qi),
                                                                    "icons/close.svg",
                                                                    11.0,
                                                                    20.0,
                                                                    true,
                                                                )
                                                                .on_click(cx.listener(
                                                                    move |v, _, _, cx| {
                                                                        if qi < v.queued.len() {
                                                                            v.queued.remove(qi);
                                                                            cx.notify();
                                                                        }
                                                                    },
                                                                )),
                                                            )
                                                    },
                                                )),
                                        )
                                    }),
                            ),
                    ),
            )
            .when(scrolled_up, |root| {
                root.child(
                    div().absolute().bottom(px(12.0)).right(px(20.0)).child(
                        div()
                            .id("codex-jump")
                            .size(px(30.0))
                            .rounded_full()
                            .bg(theme::panel_lift())
                            .border_1()
                            .border_color(theme::edge())
                            .shadow_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .tab_index(0)
                            .tooltip(text_tooltip("Jump to latest"))
                            .hover(|s| s.bg(theme::panel_hover()).border_color(theme::focus()))
                            .focus_visible(|s| s.border_color(theme::focus()))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.stream_scroll.scroll_to_bottom();
                                cx.notify();
                            }))
                            .child(icon_svg("icons/arrow-down.svg", 14.0, theme::bone())),
                    ),
                )
            })
    }

    fn render_turn(
        &self,
        turn_idx: usize,
        turn: &Turn,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = turn.id;
        let is_running = matches!(
            turn.status,
            Status::Working | Status::NeedsApproval | Status::NeedsInput | Status::Stopping
        );
        let status_row = match turn.status {
            Status::Working => Some(("Working", theme::ash())),
            Status::NeedsApproval => Some(("Needs approval", theme::modified())),
            Status::NeedsInput => Some(("Needs input", theme::focus())),
            Status::Stopping => Some(("Stopping", theme::modified())),
            Status::Stopped => Some(("Stopped", theme::ash())),
            Status::Failed => Some(("Failed", theme::error())),
            Status::Complete => None,
        };
        let duration = (is_running || turn.elapsed_secs.is_some())
            .then(|| format_duration(turn.elapsed_secs()));
        let live_step = is_running
            .then(|| agent_ui::active_plan_step_summary(&self.plan))
            .flatten();
        let fallback_answer = (!is_running && turn.answer.is_empty())
            .then(|| turn.latest_progress().map(str::to_owned))
            .flatten();
        let displayed_answer = if !turn.answer.is_empty() {
            Some(turn.answer.as_str())
        } else {
            fallback_answer.as_deref()
        };
        let copy_target = CopyTarget::Turn(id);
        let copied = self.active_copy.as_ref() == Some(&copy_target);

        div()
            .debug_selector(move || format!("codex-turn-{id}"))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .when(turn.new_connection, |col| {
                col.child(
                    detail_text("New connection · Earlier context not carried forward")
                        .text_color(theme::git_ignored())
                        .border_t_1()
                        .border_color(theme::edge_soft())
                        .pt(px(8.0)),
                )
            })
            .when(
                !turn.prompt.is_empty() || !turn.attachments.is_empty(),
                |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .child(
                                question_bubble(turn, window, cx)
                                    .when(!turn.attachments.is_empty(), |bubble| {
                                        bubble.child(self.render_attachments(
                                            &turn.attachments,
                                            Some(id),
                                            cx,
                                        ))
                                    })
                                    .when(!turn.prompt.is_empty(), |bubble| {
                                        bubble.child(
                                            markdown::prose(cx)
                                                .child(gpui::StyledText::new(turn.prompt.clone())),
                                        )
                                    }),
                            ),
                    )
                },
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .when_some(status_row, |block, (status_label, status_color)| {
                        block.child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(7.0))
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(status_color)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_color)
                                        .child(status_label),
                                )
                                .when_some(duration.clone(), |row, time| {
                                    row.child(
                                        detail_text(time)
                                            .font_family(theme::mono())
                                            .text_color(theme::git_ignored()),
                                    )
                                })
                                .when_some(live_step, |row, step_summary| {
                                    row.child(agent_ui::render_live_step_chip(
                                        ("codex-live-step", id),
                                        step_summary,
                                        cx.listener(|v, _, _, cx| {
                                            v.toggle_popover(CodexPopover::Tasks, cx);
                                        }),
                                    ))
                                }),
                        )
                    })
                    .when(!turn.activity.is_empty(), |block| {
                        block.child(self.render_activity(
                            turn_idx,
                            turn,
                            status_row.is_none().then_some(duration).flatten(),
                            cx,
                        ))
                    })
                    .when_some(turn.proposed_plan.as_ref(), |block, (_, plan_md)| {
                        block.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(12.0))
                                .rounded(px(8.0))
                                .bg(theme::floor())
                                .border_1()
                                .border_color(theme::edge_soft())
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(icon_svg(
                                            "icons/checklist.svg",
                                            13.0,
                                            theme::focus(),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::bone())
                                                .child("Proposed plan"),
                                        ),
                                )
                                .children(markdown::render_markdown(
                                    id.wrapping_add(100_000),
                                    plan_md,
                                    self,
                                    cx,
                                )),
                        )
                    })
                    .when_some(displayed_answer, |block, body| {
                        block.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .children(markdown::render_markdown(id, body, self, cx)),
                        )
                    })
                    .when_some(turn.error.clone(), |block, err| {
                        block.child(
                            div()
                                .p(px(10.0))
                                .rounded(px(6.0))
                                .bg(theme::error_wash())
                                .border_1()
                                .border_color(theme::error())
                                .text_size(px(12.5))
                                .text_color(theme::error())
                                .child(err),
                        )
                    })
                    .when(!is_running && displayed_answer.is_some(), |block| {
                        let fg = if copied {
                            theme::success()
                        } else {
                            theme::git_ignored()
                        };
                        block.child(
                            div().pt(px(2.0)).flex().items_center().child(
                                div()
                                    .id(("codex-copy", id))
                                    .tab_index(0)
                                    .px(px(6.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.5))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(fg)
                                    .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                                    .focus_visible(|s| s.bg(theme::selection()))
                                    .tooltip(text_tooltip("Copy response"))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(t) = v.turns.get(turn_idx) {
                                            let text = if !t.answer.is_empty() {
                                                t.answer.clone()
                                            } else {
                                                t.latest_progress().unwrap_or_default().to_owned()
                                            };
                                            v.copy_text(CopyTarget::Turn(t.id), text, cx);
                                        }
                                    }))
                                    .child(icon_svg(
                                        if copied {
                                            "icons/check.svg"
                                        } else {
                                            "icons/copy.svg"
                                        },
                                        11.0,
                                        fg,
                                    ))
                                    .child(if copied { "Copied" } else { "Copy" }),
                            ),
                        )
                    }),
            )
    }

    fn render_activity(
        &self,
        turn_idx: usize,
        turn: &Turn,
        duration: Option<String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = turn.activity_expanded;
        let count = turn.tools.len();
        let failed = turn
            .tools
            .iter()
            .filter(|t| t.status == ToolStatus::Failed)
            .count();
        let has_notes = turn.activity.iter().any(|item| match item {
            Activity::Thought(t) | Activity::Progress { text: t, .. } => !t.trim().is_empty(),
            Activity::Tool(_) => false,
        });
        let mut parts: Vec<String> = Vec::new();
        if has_notes {
            parts.push("Reasoning".into());
        }
        if count == 1 {
            parts.push("1 tool".into());
        } else if count > 1 {
            parts.push(format!("{count} tools"));
        }
        let label = if parts.is_empty() {
            "Activity".into()
        } else {
            parts.join(" · ")
        };

        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id(("codex-activities", turn.id))
                    .debug_selector(|| format!("codex-activities-{}", turn.id))
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .tab_index(0)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .py(px(1.5))
                    .text_size(px(11.5))
                    .text_color(theme::git_ignored())
                    .hover(|s| s.text_color(theme::ash()))
                    .focus_visible(|s| s.bg(theme::selection()))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(t) = v.turns.get_mut(turn_idx) {
                            t.activity_expanded = !t.activity_expanded;
                            cx.notify();
                        }
                    }))
                    .child(icon_svg(
                        if expanded {
                            "icons/chevron-down.svg"
                        } else {
                            "icons/chevron-right.svg"
                        },
                        10.0,
                        theme::git_ignored(),
                    ))
                    .child(label)
                    .when_some(duration, |row, time| {
                        row.child(
                            detail_text(format!("· {time}"))
                                .font_family(theme::mono())
                                .text_color(theme::git_ignored()),
                        )
                    })
                    .when(failed > 0, |row| {
                        row.child(
                            detail_text(format!("· {failed} failed")).text_color(theme::modified()),
                        )
                    }),
            )
            .when(expanded, |col| {
                col.child(
                    div()
                        .id(("codex-activity-body", turn.id))
                        .max_h(px(260.0))
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .w_full()
                        .min_w_0()
                        .pl(px(12.0))
                        .pr(px(10.0))
                        .py(px(7.0))
                        .rounded_r(px(7.0))
                        .border_l_2()
                        .border_color(theme::tint(theme::edge(), 0.65))
                        .bg(theme::tint(theme::floor(), 0.45))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(turn.activity.iter().enumerate().filter_map(|(ai, item)| {
                            match item {
                                Activity::Thought(text) => {
                                    let text = text.trim();
                                    (!text.is_empty()).then(|| {
                                        markdown::render_thought_markdown(
                                            turn.id.wrapping_mul(1000) + ai as u64,
                                            text,
                                            self,
                                            cx,
                                        )
                                        .into_any_element()
                                    })
                                }
                                Activity::Progress { text, .. } => {
                                    let text = text.trim();
                                    (!text.is_empty()).then(|| {
                                        markdown::render_thought_markdown(
                                            turn.id.wrapping_mul(1000) + ai as u64,
                                            text,
                                            self,
                                            cx,
                                        )
                                        .into_any_element()
                                    })
                                }
                                Activity::Tool(index) => turn.tools.get(*index).map(|tool| {
                                    self.render_tool_row(turn_idx, turn, *index, tool, cx)
                                        .into_any_element()
                                }),
                            }
                        })),
                )
            })
    }

    fn render_approval_card(
        &self,
        req_idx: usize,
        req: &CodexApprovalRequest,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut detail_lines: Vec<String> = Vec::new();
        let mut actions: Vec<AnyElement> = Vec::new();

        match &req.kind {
            CodexApprovalKind::Command {
                command,
                cwd,
                network_host,
                human_only,
                proposed_execpolicy,
                proposed_network_policy,
            } => {
                detail_lines.push(command.clone());
                if let Some(dir) = cwd.as_deref().filter(|s| !s.is_empty()) {
                    detail_lines.push(format!("cwd: {dir}"));
                }
                if let Some(host) = network_host.as_deref() {
                    detail_lines.push(format!("network: {host}"));
                }
                actions.push(
                    button(
                        ("codex-apr-accept", req_idx),
                        "Allow once",
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Accept, cx);
                    }))
                    .into_any_element(),
                );
                if !human_only {
                    actions.push(
                        button(
                            ("codex-apr-session", req_idx),
                            "Allow for session",
                            ButtonVariant::Secondary,
                            28.0,
                            12.0,
                            true,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.respond_approval(
                                req_idx,
                                CodexApprovalDecision::AcceptForSession,
                                cx,
                            );
                        }))
                        .into_any_element(),
                    );
                }
                if let Some(amendment) = proposed_execpolicy.clone() {
                    actions.push(
                        button(
                            ("codex-apr-execpolicy", req_idx),
                            "Always allow similar",
                            ButtonVariant::Secondary,
                            28.0,
                            12.0,
                            true,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.respond_approval(
                                req_idx,
                                CodexApprovalDecision::AcceptWithExecpolicy(amendment.clone()),
                                cx,
                            );
                        }))
                        .into_any_element(),
                    );
                }
                if !human_only {
                    for (ni, (action, host)) in proposed_network_policy.iter().enumerate() {
                        let label = if action == "allow" {
                            format!("Always allow {host}")
                        } else {
                            format!("Always deny {host}")
                        };
                        let act = action.clone();
                        let h = host.clone();
                        actions.push(
                            button(
                                ("codex-apr-net", req_idx * 16 + ni),
                                label,
                                ButtonVariant::Secondary,
                                28.0,
                                10.0,
                                true,
                            )
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.respond_approval(
                                    req_idx,
                                    CodexApprovalDecision::ApplyNetworkPolicy {
                                        action: act.clone(),
                                        host: h.clone(),
                                    },
                                    cx,
                                );
                            }))
                            .into_any_element(),
                        );
                    }
                }
                actions.push(
                    button(
                        ("codex-apr-decline", req_idx),
                        "Decline",
                        ButtonVariant::Danger,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Decline, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-cancel", req_idx),
                        "Stop turn",
                        ButtonVariant::Quiet,
                        28.0,
                        10.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Cancel, cx);
                    }))
                    .into_any_element(),
                );
            }
            CodexApprovalKind::FileChange { grant_root } => {
                if let Some(tool) = self
                    .turns
                    .last()
                    .and_then(|t| t.tools.iter().find(|tool| tool.id == req.item_id))
                {
                    detail_lines.push(tool.title.to_string());
                }
                if let Some(root) = grant_root.as_deref() {
                    detail_lines.push(format!("writable root: {root}"));
                }
                actions.push(
                    button(
                        ("codex-apr-fc-accept", req_idx),
                        "Allow once",
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Accept, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-fc-session", req_idx),
                        "Allow for session",
                        ButtonVariant::Secondary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::AcceptForSession, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-fc-decline", req_idx),
                        "Decline",
                        ButtonVariant::Danger,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Decline, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-fc-cancel", req_idx),
                        "Stop turn",
                        ButtonVariant::Quiet,
                        28.0,
                        10.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Cancel, cx);
                    }))
                    .into_any_element(),
                );
            }
            CodexApprovalKind::Permissions {
                cwd,
                summary,
                requested,
            } => {
                detail_lines.push(summary.clone());
                if !cwd.is_empty() {
                    detail_lines.push(format!("cwd: {cwd}"));
                }
                let perms_turn = requested.clone();
                let perms_sess = requested.clone();
                actions.push(
                    button(
                        ("codex-apr-perm-turn", req_idx),
                        "Allow for turn",
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(
                            req_idx,
                            CodexApprovalDecision::GrantPermissions {
                                permissions: perms_turn.clone(),
                                session_scope: false,
                            },
                            cx,
                        );
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-perm-sess", req_idx),
                        "Allow for session",
                        ButtonVariant::Secondary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(
                            req_idx,
                            CodexApprovalDecision::GrantPermissions {
                                permissions: perms_sess.clone(),
                                session_scope: true,
                            },
                            cx,
                        );
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-perm-deny", req_idx),
                        "Decline",
                        ButtonVariant::Danger,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Decline, cx);
                    }))
                    .into_any_element(),
                );
            }
            CodexApprovalKind::LegacyCommand { command, cwd } => {
                detail_lines.push(command.clone());
                if !cwd.is_empty() {
                    detail_lines.push(format!("cwd: {cwd}"));
                }
                actions.push(
                    button(
                        ("codex-apr-lc-accept", req_idx),
                        "Allow once",
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Accept, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-lc-session", req_idx),
                        "Allow for session",
                        ButtonVariant::Secondary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::AcceptForSession, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-lc-decline", req_idx),
                        "Decline",
                        ButtonVariant::Danger,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Decline, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-lc-cancel", req_idx),
                        "Stop turn",
                        ButtonVariant::Quiet,
                        28.0,
                        10.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Cancel, cx);
                    }))
                    .into_any_element(),
                );
            }
            CodexApprovalKind::LegacyPatch { files, grant_root } => {
                if !files.is_empty() {
                    detail_lines.push(files.join("\n"));
                }
                if let Some(root) = grant_root.as_deref() {
                    detail_lines.push(format!("writable root: {root}"));
                }
                actions.push(
                    button(
                        ("codex-apr-lp-accept", req_idx),
                        "Allow once",
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Accept, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-lp-session", req_idx),
                        "Allow for session",
                        ButtonVariant::Secondary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::AcceptForSession, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        ("codex-apr-lp-decline", req_idx),
                        "Decline",
                        ButtonVariant::Danger,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.respond_approval(req_idx, CodexApprovalDecision::Decline, cx);
                    }))
                    .into_any_element(),
                );
            }
        }

        let detail = (!detail_lines.is_empty()).then(|| detail_lines.join("\n"));

        div()
            .id(("codex-approval-card", req_idx))
            .debug_selector(move || format!("codex-approval-{req_idx}"))
            .flex_shrink_0()
            .w_full()
            .p(px(14.0))
            .rounded(px(8.0))
            .bg(theme::floor())
            .border_1()
            .border_color(theme::modified())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon_svg("icons/shield.svg", 15.0, theme::modified()))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.0))
                            .text_color(theme::bone())
                            .child(req.title.clone()),
                    ),
            )
            .when_some(req.reason.clone(), |card, reason| {
                card.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::ash())
                        .child(reason),
                )
            })
            .when_some(detail, |card, text| {
                card.child(
                    div()
                        .p(px(8.0))
                        .rounded(px(5.0))
                        .bg(theme::canvas())
                        .border_1()
                        .border_color(theme::edge_soft())
                        .font_family(theme::mono())
                        .text_size(px(11.5))
                        .text_color(theme::bone())
                        .child(text),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(actions),
            )
    }

    fn render_tool_row(
        &self,
        turn_idx: usize,
        turn: &Turn,
        tool_idx: usize,
        tool: &Tool,
        cx: &mut Context<Self>,
    ) -> Div {
        let (glyph, color) = match tool.status {
            ToolStatus::Complete => ("✓", theme::success()),
            ToolStatus::Failed => ("✕", theme::error()),
            ToolStatus::Stopped => ("–", theme::git_ignored()),
            ToolStatus::Running => ("◌", theme::focus()),
        };
        let right_label = (turn.elapsed_secs.is_some()
            || matches!(
                turn.status,
                Status::Working | Status::NeedsApproval | Status::NeedsInput | Status::Stopping
            ))
        .then(|| format_duration(tool.elapsed_secs()));
        let edit_diff = tool
            .edit
            .as_ref()
            .filter(|e| e.added + e.removed > 0)
            .map(|e| (e.added, e.removed));
        let has_edit_preview = tool.edit.as_ref().is_some_and(|e| !e.lines.is_empty());
        let is_expanded = turn.expanded_tool_ids.contains(&tool.id);
        let tool_id = tool.id.clone();
        let open_file = tool.file_path.clone();
        let has_output = tool.output_preview.is_some() || has_edit_preview;

        div()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id((
                        "codex-tool-row",
                        turn.id.wrapping_mul(1000) + tool_idx as u64,
                    ))
                    .py(px(2.0))
                    .px(px(4.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .when(has_output || open_file.is_some(), |r| {
                        r.tab_index(0)
                            .cursor_pointer()
                            .focus_visible(|s| s.bg(theme::selection()))
                            .hover(|s| s.bg(theme::panel_hover()))
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if has_output {
                            if let Some(t) = v.turns.get_mut(turn_idx) {
                                if !t.expanded_tool_ids.remove(&tool_id) {
                                    t.expanded_tool_ids.insert(tool_id.clone());
                                }
                                cx.notify();
                            }
                        } else if let Some(path) = &open_file {
                            v.open_workspace_path(path, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .w(px(13.0))
                                    .text_size(px(11.5))
                                    .text_color(color)
                                    .flex_shrink_0()
                                    .child(glyph),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(px(12.0))
                                    .text_color(if tool.status == ToolStatus::Failed {
                                        theme::error()
                                    } else {
                                        theme::ash()
                                    })
                                    .flex_shrink_0()
                                    .child(tool.verb()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme::mono())
                                    .text_size(px(11.5))
                                    .text_color(theme::git_ignored())
                                    .child(tool.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(edit_diff, |row, (added, removed)| {
                                row.child(
                                    detail_text(format!("+{added}"))
                                        .font_family(theme::mono())
                                        .text_color(theme::success()),
                                )
                                .child(
                                    detail_text(format!("−{removed}"))
                                        .font_family(theme::mono())
                                        .text_color(theme::error()),
                                )
                            })
                            .when_some(right_label, |row, label| {
                                row.child(
                                    detail_text(label)
                                        .max_w(px(140.0))
                                        .truncate()
                                        .font_family(theme::mono())
                                        .text_color(theme::git_ignored()),
                                )
                            }),
                    ),
            )
            .when(is_expanded, |col| {
                col.when_some(tool.output_preview.clone(), |c, out| {
                    c.child(
                        div()
                            .id((
                                "codex-tool-out",
                                turn.id.wrapping_mul(1000) + tool_idx as u64,
                            ))
                            .ml(px(20.0))
                            .p(px(9.0))
                            .rounded(px(6.0))
                            .bg(theme::floor())
                            .border_1()
                            .border_color(theme::edge_soft())
                            .min_w_0()
                            .flex_shrink_0()
                            .font_family(theme::mono())
                            .text_size(px(11.0))
                            .line_height(px(16.0))
                            .text_color(theme::ash())
                            .child(out),
                    )
                })
                .when(tool.output_preview.is_none() && has_edit_preview, |c| {
                    let Some(edit) = &tool.edit else { return c };
                    let path = edit.path.clone();
                    c.child(
                        div()
                            .id((
                                "codex-tool-diff",
                                turn.id.wrapping_mul(1000) + tool_idx as u64,
                            ))
                            .ml(px(20.0))
                            .rounded(px(6.0))
                            .bg(theme::floor())
                            .border_1()
                            .border_color(theme::edge_soft())
                            .overflow_hidden()
                            .font_family(theme::mono())
                            .text_size(px(11.0))
                            .child(
                                div()
                                    .id((
                                        "codex-tool-diff-open",
                                        turn.id.wrapping_mul(1000) + tool_idx as u64,
                                    ))
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .border_b_1()
                                    .border_color(theme::edge_soft())
                                    .cursor_pointer()
                                    .text_color(theme::ash())
                                    .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.open_workspace_path(&path, cx);
                                    }))
                                    .child(edit.path.clone()),
                            )
                            .children(edit.lines.iter().map(|line| {
                                let (sign, text, bg) = match line {
                                    CodexDiffLine::Added(text) => ("+", text, theme::diff_added()),
                                    CodexDiffLine::Removed(text) => {
                                        ("−", text, theme::diff_removed())
                                    }
                                };
                                div()
                                    .bg(bg)
                                    .px(px(9.0))
                                    .line_height(px(17.0))
                                    .text_color(theme::bone())
                                    .child(format!("{sign} {text}"))
                            })),
                    )
                })
            })
    }
}

impl Render for CodexPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_history = self.viewing_history;
        div()
            .id("codex-pane")
            .debug_selector(|| "codex-pane".into())
            .overflow_hidden()
            .whitespace_normal()
            .key_context("CodexPane")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .relative()
            .bg(theme::canvas())
            .font_family(chrome::CHROME_FONT)
            .text_color(theme::bone())
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_pane_key_down))
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                v.handle_dropped_paths(paths, cx);
            }))
            .when_some(self.banner_notice.clone(), |root, note| {
                root.child(
                    div()
                        .w_full()
                        .px(px(16.0))
                        .py(px(6.0))
                        .bg(theme::floor())
                        .border_b_1()
                        .border_color(theme::edge_soft())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(detail_text(note).text_color(theme::focus()))
                        .child(
                            icon_button("codex-notice-close", "icons/close.svg", 11.0, 20.0, true)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.banner_notice = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(!show_history && !self.delegated, |root| {
                root.child(self.render_conversation_header(cx))
            })
            .child(if show_history {
                self.render_history_landing(cx).into_any_element()
            } else {
                self.render_stream(window, cx).into_any_element()
            })
            .when(!show_history, |root| {
                root.when_some(
                    agent_ui::render_docked_prompts(&self.pending_prompts, self, cx),
                    |root, tray| root.child(tray),
                )
            })
            .child(self.render_composer(window, cx))
            .when_some(self.render_right_popover(cx), |root, pop| root.child(pop))
            .when_some(self.capabilities.as_ref(), |root, (sheet, _)| {
                root.child(sheet.clone())
            })
            .when_some(self.image_preview.as_ref(), |root, (label, image)| {
                root.child(self.render_image_preview(label, image, cx))
            })
    }
}

fn question_bubble(turn: &Turn, window: &Window, cx: &gpui::App) -> Div {
    let font = crate::services::terminal_font::AgentFont::global(cx);
    let text = &turn.prompt;
    let max_width = px(640.0);
    let width = if turn.attachments.is_empty() && text.len() <= 160 && !text.contains(['\r', '\n'])
    {
        let mut run = gpui::TextStyle::default().to_run(text.len());
        run.font = gpui::font(font.family.clone());
        let line = window
            .text_system()
            .layout_line(text, px(font.size), &[run], None);
        (line.width.ceil() + px(32.0)).min(max_width)
    } else {
        max_width
    };
    div()
        .w(gpui::relative(0.86))
        .max_w(width)
        .min_w_0()
        .flex_shrink_0()
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(13.0))
        .bg(theme::panel_lift())
        .flex()
        .flex_col()
        .gap(px(7.0))
}

fn header_action_btn(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(px(12.5))
        .text_color(theme::ash())
        .when(!enabled, |el| el.opacity(0.45))
        .when(enabled, |el| {
            el.cursor_pointer()
                .tab_index(0)
                .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                .focus_visible(|s| s.border_1().border_color(theme::focus()))
                .on_click(on_click)
        })
        .child(icon_svg(icon, 13.0, theme::ash()))
        .child(label)
}

pub(super) fn status_badge(value: &'static str, color: Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .h(px(22.0))
        .rounded_full()
        .bg(theme::floor())
        .border_1()
        .border_color(theme::edge_soft())
        .flex_shrink_0()
        .child(div().size(px(5.0)).rounded_full().bg(color))
        .child(detail_text(value).text_color(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_activity_updates_in_place_and_stops_pending_tools() {
        let mut turn = Turn::new(1, "Trace the flow", Vec::new(), false, Status::Working);
        turn.append_thought("Checking layout cache");
        turn.upsert_tool(
            CodexToolInfo {
                id: "a".into(),
                kind: CodexToolKind::Command,
                title: "cargo test".into(),
                file_path: None,
                output_preview: None,
                edit: None,
            },
            ToolStatus::Running,
        );
        turn.upsert_tool(
            CodexToolInfo {
                id: "b".into(),
                kind: CodexToolKind::FileChange,
                title: "src/app.rs".into(),
                file_path: Some("src/app.rs".into()),
                output_preview: None,
                edit: None,
            },
            ToolStatus::Running,
        );
        turn.upsert_tool(
            CodexToolInfo {
                id: "a".into(),
                kind: CodexToolKind::Command,
                title: "cargo test".into(),
                file_path: None,
                output_preview: Some("ok".into()),
                edit: None,
            },
            ToolStatus::Complete,
        );
        turn.finish(Status::Stopped, None);
        assert_eq!(turn.tools.len(), 2);
        assert_eq!(turn.activity.len(), 3);
        assert!(turn.tools[0].status == ToolStatus::Complete);
        assert_eq!(turn.tools[0].output_preview.as_deref(), Some("ok"));
        assert!(turn.tools[1].status == ToolStatus::Stopped);
        assert!(turn.elapsed_secs.is_some());
    }

    #[test]
    fn turn_keeps_progress_commentary_separate_from_final_answer() {
        let mut turn = Turn::new(1, "Audit codex", Vec::new(), false, Status::Working);
        turn.append_progress("p1", "Reading files");
        turn.append_progress("p1", "...");
        assert_eq!(turn.latest_progress(), Some("Reading files..."));
        assert!(turn.answer.is_empty());

        turn.answer.push_str("Preliminary note");
        turn.promote_answer_to_progress();
        assert!(turn.answer.is_empty());
        assert_eq!(turn.progress_count(), 2);
        assert_eq!(turn.latest_progress(), Some("Preliminary note"));

        turn.answer.push_str("Final verified answer.");
        turn.finish(Status::Complete, None);
        assert_eq!(turn.answer, "Final verified answer.");
        assert_eq!(turn.progress_count(), 2);
    }
}
