//! Native Antigravity (AGY CLI) agent pane backed by `agy acp --stdio`.

use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use gpui::{
    AnyElement, ClipboardItem, Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle,
    FontWeight, IntoElement, KeyDownEvent, PathPromptOptions, Render, ScrollHandle, SharedString,
    Stateful, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

use self::state::{
    AgyState, AutocompleteState, ComposerMenu, ConnectionState, ConversationTurn, CopyTarget,
    QueuedPrompt, RightPopover, RuleBucket, TurnStatus, detect_autocomplete_trigger,
    format_duration, format_relative_time,
};
use crate::services::agent_bridge::{
    AgentStatus, ModelSetup, TurnSnapshot, TurnState, WorkerModel,
};
use crate::services::agy::{
    AgyEvent, AgyLaunchConfig, AgyWorker,
    context::{self, ContextAttachment},
    protocol::{
        PermissionOptionKind, PermissionOutcome, PermissionRequest, SessionUpdate, ToolCallStatus,
    },
    settings as agy_settings,
};
use crate::services::clipboard;
use crate::services::elicitation::{ElicitationResponse, validate_safe_external_url};
use crate::theme::{self, terminal_manager as chrome};
use crate::views::agent_ui::{self, ElicitationPromptState, InteractivePrompt, PromptHost};
use crate::views::controls::{
    ButtonVariant, FocusVisible, button, detail_text, icon_button, icon_svg, text_tooltip,
};
use crate::views::markdown::{self, MarkdownHost, MarkdownLinkAction};

mod attachments;
mod composer;
mod overlays;
pub(crate) mod state;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgyPaneEvent {
    OpenFile(PathBuf),
    MetadataChanged,
}

pub(crate) struct AgyPane {
    bridge_server: Option<crate::services::capabilities::Server>,
    chat_generation: u64,
    delegated: bool,
    injected_instructions: Option<String>,
    pub(super) model_setup: ModelSetup,
    pending_worker_option: Option<(String, String)>,
    session_start_error: bool,
    servers: Vec<crate::services::capabilities::Server>,
    capabilities: super::capabilities::Overlay,
    custom_agent: Option<String>,
    outside_project: bool,
    pub(super) workspace: PathBuf,
    pub(super) git_branch: Option<SharedString>,
    focus_handle: FocusHandle,
    preview_focus: FocusHandle,
    image_preview: Option<(String, Arc<gpui::Image>)>,
    stream_scroll: ScrollHandle,
    history_scroll: ScrollHandle,
    menu_trigger: Option<gpui::Bounds<gpui::Pixels>>,
    pub(super) composer_input: Entity<InputState>,
    history_search: Entity<InputState>,
    pub(super) rule_input: Entity<InputState>,
    worker: Option<AgyWorker>,
    generation: u64,
    event_task: Option<Task<()>>,
    tick_task: Option<Task<()>>,
    copy_reset_task: Option<Task<()>>,
    file_search_cancel: Option<Arc<AtomicBool>>,
    file_search_gen: u64,
    _file_search_task: Option<Task<()>>,
    pending_elicitations: Vec<InteractivePrompt>,
    _subs: [Subscription; 3],
    pub(super) s: AgyState,
}

impl EventEmitter<AgyPaneEvent> for AgyPane {}

impl PromptHost for AgyPane {
    fn prompt_prefix(&self) -> &'static str {
        "agy"
    }

    fn interactive_prompt_mut(&mut self, idx: usize) -> Option<&mut InteractivePrompt> {
        self.pending_elicitations.get_mut(idx)
    }

    fn submit_interactive_prompt(
        &mut self,
        idx: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(InteractivePrompt::Elicitation(state)) = self.pending_elicitations.get(idx) else {
            return;
        };
        let req_id = state.request.request_id.clone();
        match state.build_content(cx) {
            Ok(content) => {
                self.pending_elicitations.remove(idx);
                if let Some(worker) = &self.worker {
                    worker.respond_elicitation(&req_id, &ElicitationResponse::Accept(content));
                }
                self.sync_turn_attention_status();
                cx.emit(AgyPaneEvent::MetadataChanged);
                cx.notify();
            }
            Err(msg) => {
                if let Some(InteractivePrompt::Elicitation(st)) =
                    self.pending_elicitations.get_mut(idx)
                {
                    st.error = Some(msg.into());
                }
                cx.notify();
            }
        }
    }

    fn dismiss_interactive_prompt(&mut self, idx: usize, cancel: bool, cx: &mut Context<Self>) {
        if idx >= self.pending_elicitations.len() {
            return;
        }
        let prompt = self.pending_elicitations.remove(idx);
        if let Some(worker) = &self.worker {
            let response = if cancel {
                ElicitationResponse::Cancel
            } else {
                ElicitationResponse::Decline
            };
            worker.respond_elicitation(prompt.request_id(), &response);
        }
        self.sync_turn_attention_status();
        cx.emit(AgyPaneEvent::MetadataChanged);
        cx.notify();
    }

    fn open_prompt_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Some(safe) = validate_safe_external_url(url) {
            cx.open_url(safe);
        } else {
            self.s.banner_notice = Some("Blocked unsafe link.".into());
            cx.notify();
        }
    }
}

impl MarkdownHost for AgyPane {
    fn id_prefix(&self) -> &'static str {
        "agy"
    }

    fn active_copy(&self) -> Option<&CopyTarget> {
        self.s.active_copy.as_ref()
    }

    fn table_sort(&self, turn_id: u64, offset: usize) -> Option<state::TableSort> {
        self.s.table_sorts.get(&(turn_id, offset)).copied()
    }

    fn copy_text(&mut self, target: CopyTarget, text: String, cx: &mut Context<Self>) {
        AgyPane::copy_text(self, target, text, cx);
    }

    fn cycle_table_sort(
        &mut self,
        turn_id: u64,
        offset: usize,
        col: usize,
        cx: &mut Context<Self>,
    ) {
        self.s.cycle_table_sort(turn_id, offset, col);
        cx.notify();
    }

    fn reset_table_sort(&mut self, turn_id: u64, offset: usize, cx: &mut Context<Self>) {
        self.s.table_sorts.remove(&(turn_id, offset));
        cx.notify();
    }

    fn open_markdown_link(&mut self, destination: &str, cx: &mut Context<Self>) {
        match markdown::resolve_markdown_link(&self.workspace, destination) {
            Ok(MarkdownLinkAction::OpenUrl(url)) => cx.open_url(&url),
            Ok(MarkdownLinkAction::OpenWorkspaceFile(path)) => {
                cx.emit(AgyPaneEvent::OpenFile(path));
            }
            Err(message) => {
                self.s.banner_notice = Some(message.into());
                cx.notify();
            }
        }
    }

    #[cfg(test)]
    fn record_markdown_layout(
        &self,
        cx: &gpui::App,
        turn_id: u64,
        offset: usize,
        styled: &gpui::StyledText,
    ) {
        tests::record_layout(cx, turn_id, Some(offset), styled);
    }
}

impl AgyPane {
    pub(crate) fn new(
        workspace: PathBuf,
        git_branch: Option<SharedString>,
        bridge_server: Option<crate::services::capabilities::Server>,
        auto_worker: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = agy_settings::load(&workspace).unwrap_or_default();
        if auto_worker {
            settings.default_mode = "auto".into();
            settings.skip_permissions = true;
        }
        let mut pane = Self::with_settings(workspace, git_branch, settings, window, cx);
        pane.bridge_server = if auto_worker { None } else { bridge_server };
        pane.delegated = auto_worker;
        if auto_worker {
            pane.s.viewing_history = false;
        }
        pane.start_worker(window, cx);
        pane
    }

    #[cfg(test)]
    pub(super) fn for_bridge_test(
        worker: AgyWorker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane =
            Self::with_settings("test-project".into(), None, Default::default(), window, cx);
        pane.worker = Some(worker);
        pane.s.connection = ConnectionState::Ready;
        pane.s.session_id = Some("test-session".into());
        pane.s.viewing_history = false;
        pane
    }

    fn with_settings(
        workspace: PathBuf,
        git_branch: Option<SharedString>,
        settings: agy_settings::AgySettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let composer_input = cx.new(|cx| {
            InputState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Ask anything…  @ files · / commands")
        });
        let history_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search history…"));
        let rule_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. command(cargo test)"));

        let composer_sub = cx.subscribe_in(
            &composer_input,
            window,
            |v, input, ev: &InputEvent, w, cx| {
                if matches!(ev, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    v.on_composer_text_changed(&val, w, cx);
                } else if matches!(ev, InputEvent::Focus) {
                    v.s.composer_menu = None;
                    cx.notify();
                }
            },
        );
        let search_sub = cx.subscribe(&history_search, |v, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                v.s.search_query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let rule_sub = cx.subscribe_in(&rule_input, window, |v, _, ev: &InputEvent, w, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                v.add_permission_rule(w, cx);
            }
        });

        let s = AgyState {
            current_mode: settings.default_mode.clone(),
            settings,
            ..Default::default()
        };

        Self {
            bridge_server: None,
            chat_generation: 0,
            delegated: false,
            injected_instructions: None,
            model_setup: ModelSetup::Ready,
            pending_worker_option: None,
            session_start_error: false,
            servers: vec![],
            capabilities: None,
            custom_agent: None,
            outside_project: false,
            workspace,
            git_branch,
            focus_handle,
            preview_focus: cx.focus_handle(),
            image_preview: None,
            stream_scroll: ScrollHandle::new(),
            history_scroll: ScrollHandle::new(),
            menu_trigger: None,
            composer_input,
            history_search,
            rule_input,
            worker: None,
            generation: 0,
            event_task: None,
            tick_task: None,
            copy_reset_task: None,
            file_search_cancel: None,
            file_search_gen: 0,
            _file_search_task: None,
            pending_elicitations: Vec::new(),
            _subs: [composer_sub, search_sub, rule_sub],
            s,
        }
    }

    pub(crate) fn title(&self) -> SharedString {
        self.s.tab_title().into()
    }

    pub(crate) fn is_working(&self) -> bool {
        self.s.is_working()
    }

    pub(crate) fn needs_attention(&self) -> bool {
        self.s.needs_attention() || !self.pending_elicitations.is_empty()
    }

    fn cancel_pending_interactive_requests(&mut self) {
        if let Some(worker) = &self.worker {
            for req in self.s.pending_permissions.drain(..) {
                worker.respond_permission(&req.request_id, &PermissionOutcome::Cancelled);
            }
            for prompt in self.pending_elicitations.drain(..) {
                worker.respond_elicitation(prompt.request_id(), &ElicitationResponse::Cancel);
            }
        } else {
            self.s.pending_permissions.clear();
            self.pending_elicitations.clear();
        }
    }

    fn sync_turn_attention_status(&mut self) {
        let has_perms = !self.s.pending_permissions.is_empty();
        let has_elicit = !self.pending_elicitations.is_empty();
        if let Some(turn) = self.active_turn_mut()
            && matches!(
                turn.status,
                TurnStatus::Working | TurnStatus::NeedsApproval | TurnStatus::NeedsInput
            )
        {
            turn.status = if has_perms {
                TurnStatus::NeedsApproval
            } else if has_elicit {
                TurnStatus::NeedsInput
            } else {
                TurnStatus::Working
            };
        }
    }

    pub(crate) fn set_git_branch(&mut self, branch: Option<SharedString>, cx: &mut Context<Self>) {
        if self.git_branch != branch {
            self.git_branch = branch;
            cx.notify();
        }
    }

    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_preview.is_some() {
            self.preview_focus.focus(window);
            return;
        }
        self.composer_input
            .update(cx, |inp, cx| inp.focus(window, cx));
    }

    pub(crate) fn start_new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_worker_model();
        self.image_preview = None;
        self.cancel_pending_interactive_requests();
        if let Some(old_id) = self.s.session_id.take()
            && let Some(worker) = &self.worker
        {
            worker.close_session(&old_id);
        }
        self.chat_generation = self.chat_generation.wrapping_add(1);
        self.injected_instructions = None;
        self.session_start_error = false;
        self.outside_project = false;
        self.s.reset_conversation();
        self.tick_task = None;
        self.s.viewing_history = false;
        self.s.loading_conversation = false;
        self.update_composer_placeholder(window, cx);
        let servers = self.all_mcp_servers();
        if let Some(worker) = &self.worker {
            worker.list_sessions(Some(self.workspace.as_path()));
            worker.new_session(&self.workspace, &servers);
        }
        self.focus(window, cx);
        cx.emit(AgyPaneEvent::MetadataChanged);
        cx.notify();
    }

    pub(super) fn copy_text(&mut self, target: CopyTarget, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.s.copy_gen = self.s.copy_gen.wrapping_add(1);
        let gen_id = self.s.copy_gen;
        self.s.active_copy = Some(target);
        self.copy_reset_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = view.update(cx, |v, cx| {
                if v.s.copy_gen == gen_id {
                    v.s.active_copy = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn restart_worker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_worker_model();
        self.cancel_pending_interactive_requests();
        self.chat_generation = self.chat_generation.wrapping_add(1);
        self.injected_instructions = None;
        self.session_start_error = false;
        self.outside_project = false;
        self.s.reset_conversation();
        self.tick_task = None;
        self.s.session_id = None;
        self.s.viewing_history = true;
        self.s.popover = None;
        self.start_worker(window, cx);
        cx.emit(AgyPaneEvent::MetadataChanged);
    }

    fn start_worker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1).max(1);
        let gen_id = self.generation;
        self.s.connection = ConnectionState::Connecting;
        self.s.loading_sessions = true;
        self.s.banner_notice = None;
        let launch = AgyLaunchConfig {
            agent: self.custom_agent.clone(),
            workspace: self.workspace.clone(),
            sandbox: self.s.settings.sandbox_enabled,
            skip_permissions: self.s.settings.skip_permissions,
            additional_dirs: self.s.settings.additional_dirs.clone(),
        };
        let worker = AgyWorker::spawn(launch);
        let rx = worker.events();
        self.worker = Some(worker);
        let handle = window.window_handle();
        self.event_task = Some(cx.spawn(async move |view, cx| {
            while let Ok(ev) = rx.recv().await {
                let mut batch = vec![ev];
                while batch.len() < 32
                    && let Ok(more) = rx.try_recv()
                {
                    batch.push(more);
                }
                let keep = handle
                    .update(cx, |_, w, cx| {
                        view.update(cx, |v, cx| {
                            if v.generation != gen_id {
                                return false;
                            }
                            for item in batch {
                                v.handle_agy_event(item, w, cx);
                            }
                            true
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub(super) fn handle_agy_event(
        &mut self,
        event: AgyEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AgyEvent::Connected(info) => {
                self.s.agent_info = info;
                self.s.connection = ConnectionState::Ready;
                self.session_start_error = false;
                let servers = self.all_mcp_servers();
                if let Some(worker) = &self.worker {
                    worker.list_sessions(Some(&self.workspace));
                    worker.new_session(&self.workspace, &servers);
                }
            }
            AgyEvent::AuthRequired { message } => {
                self.s.connection = ConnectionState::AuthRequired(message);
                cx.emit(AgyPaneEvent::MetadataChanged);
                self.s.loading_sessions = false;
                self.s.loading_conversation = false;
            }
            AgyEvent::SessionsListed {
                project_only,
                sessions,
            } => {
                self.s.loading_sessions = false;
                if project_only {
                    self.s.project_sessions = sessions;
                } else {
                    self.s.all_sessions = sessions;
                }
            }
            AgyEvent::SessionOpened { replayed, opened } => {
                self.session_start_error = false;
                self.s.session_id = Some(opened.session_id);
                if self.delegated || !opened.config_options.is_empty() {
                    self.s.config_options = opened.config_options;
                }
                if let Some(mode) = opened.current_mode {
                    self.s.current_mode = mode;
                }
                if let Some(tier) = opened.tier_name {
                    self.s.agent_info.tier_name = Some(tier);
                }
                if replayed {
                    self.s.loading_conversation = false;
                    self.s.viewing_history = false;
                    for turn in &mut self.s.turns {
                        if turn.status == TurnStatus::Working {
                            turn.status = TurnStatus::Completed;
                        }
                    }
                    self.s.settle_replayed_subagents();
                    self.update_composer_placeholder(window, cx);
                    self.scroll_to_bottom();
                } else if !self.s.settings.default_mode.is_empty()
                    && self.s.current_mode != self.s.settings.default_mode
                    && let Some(sid) = self.s.session_id.clone()
                    && let Some(worker) = &self.worker
                {
                    let mode = &self.s.settings.default_mode;
                    if worker.set_config_option(&sid, "mode", mode) && self.delegated {
                        self.pending_worker_option = Some(("mode".into(), mode.clone()));
                    }
                }
                self.apply_worker_model();
                cx.emit(AgyPaneEvent::MetadataChanged);
            }
            AgyEvent::SessionUpdate { session_id, update } => {
                if self
                    .s
                    .session_id
                    .as_deref()
                    .is_some_and(|cur| cur != session_id)
                    && !self.s.loading_conversation
                {
                    return;
                }
                self.apply_session_update(update, cx);
            }
            AgyEvent::ConfigUpdated {
                session_id,
                config_id,
                config_options,
            } => {
                if self.s.session_id.as_ref() != Some(&session_id) {
                    return;
                }
                let confirmed = self
                    .pending_worker_option
                    .as_ref()
                    .and_then(|(key, value)| {
                        (key == &config_id).then(|| {
                            config_options
                                .iter()
                                .any(|o| o.id == *key && o.current_value == *value)
                        })
                    });
                if !config_options.is_empty() {
                    if let Some(m) = config_options.iter().find(|o| o.id == "mode") {
                        self.s.current_mode = m.current_value.clone();
                    }
                    self.s.config_options = config_options;
                }
                if let Some(confirmed) = confirmed {
                    self.pending_worker_option = None;
                    let changed_model = matches!(
                        &self.model_setup,
                        ModelSetup::Pending(WorkerModel { model: Some(id), .. })
                            if self.s.config_option("thought_level").is_some_and(|o| o.id == config_id)
                            && self.bridge_selection().0 != Some(id.as_str())
                    );
                    if changed_model || (!confirmed && config_id != "mode") {
                        self.model_setup =
                            ModelSetup::Failed("AGY did not confirm the selected option.");
                    } else {
                        self.apply_worker_model();
                    }
                    cx.emit(AgyPaneEvent::MetadataChanged);
                }
            }
            AgyEvent::PermissionRequested(req) => {
                if self.bridge_server.is_some()
                    && req.mcp_server.as_deref()
                        == Some(crate::services::agent_bridge::BRIDGE_SERVER_NAME)
                    && let Some(option_id) = req.allow_option_id()
                    && let Some(worker) = &self.worker
                {
                    worker.respond_permission(
                        &req.request_id,
                        &PermissionOutcome::Selected(option_id.to_owned()),
                    );
                    return;
                }
                self.s.pending_permissions.push(req);
                self.sync_turn_attention_status();
                cx.emit(AgyPaneEvent::MetadataChanged);
                self.scroll_to_bottom();
            }
            AgyEvent::ElicitationRequested(req) => {
                if let Some(req_sid) = req.session_id.as_deref()
                    && self
                        .s
                        .session_id
                        .as_deref()
                        .is_some_and(|cur| cur != req_sid)
                {
                    if let Some(worker) = &self.worker {
                        worker.respond_elicitation(&req.request_id, &ElicitationResponse::Cancel);
                    }
                    return;
                }
                let state = ElicitationPromptState::from_request(req, window, cx);
                self.pending_elicitations
                    .push(InteractivePrompt::Elicitation(state));
                self.sync_turn_attention_status();
                cx.emit(AgyPaneEvent::MetadataChanged);
                self.scroll_to_bottom();
            }
            AgyEvent::ElicitationCompleted(eid) => {
                let before = self.pending_elicitations.len();
                self.pending_elicitations
                    .retain(|p| p.elicitation_id() != Some(eid.as_str()));
                if self.pending_elicitations.len() != before {
                    self.sync_turn_attention_status();
                    cx.emit(AgyPaneEvent::MetadataChanged);
                }
            }
            AgyEvent::PromptFinished {
                turn_id,
                stop_reason,
                usage,
            } => {
                if let Some(u) = usage {
                    self.s.usage.input_tokens = u.input_tokens;
                    self.s.usage.output_tokens = u.output_tokens;
                    self.s.usage.thought_tokens = u.thought_tokens;
                }
                self.s.pending_permissions.clear();
                self.pending_elicitations.clear();
                if let Some(turn) = self.s.turns.iter_mut().find(|t| t.id == turn_id) {
                    let secs = turn.started_at.elapsed().as_secs().max(1);
                    turn.elapsed_secs = Some(secs);
                    turn.status = if let Some(err) = stop_reason.strip_prefix("error: ") {
                        TurnStatus::Failed(err.to_owned())
                    } else if stop_reason == "cancelled" || stop_reason == "canceled" {
                        TurnStatus::Paused
                    } else {
                        TurnStatus::Completed
                    };
                }
                if self.s.active_turn_id == Some(turn_id) {
                    self.s.active_turn_id = None;
                }
                if !self.s.is_working() {
                    self.s.settle_turn_subagents(&stop_reason);
                } else {
                    self.s.pending_subagent_ops.clear();
                }
                self.sync_tick_timer(cx);
                if let Some(worker) = &self.worker {
                    worker.list_sessions(Some(self.workspace.as_path()));
                }
                // Dispatch next queued follow-up if any.
                if let Some(next) = (!self.s.queued.is_empty()).then(|| self.s.queued.remove(0)) {
                    self.dispatch_prompt(next.text, next.attachments, window, cx);
                } else {
                    self.update_composer_placeholder(window, cx);
                }
                cx.emit(AgyPaneEvent::MetadataChanged);
            }
            AgyEvent::RequestError { context, message } => {
                self.s.loading_sessions = false;
                if self.s.loading_conversation {
                    self.s.loading_conversation = false;
                    self.outside_project = true;
                    self.s.settle_replayed_subagents();
                }
                if context == "Start session" {
                    self.session_start_error = true;
                    cx.emit(AgyPaneEvent::MetadataChanged);
                }
                self.s.banner_notice = Some(format!("{context}: {message}"));
            }
            AgyEvent::Exited { message } => {
                self.s.active_turn_id = None;
                self.tick_task = None;
                self.s.pending_permissions.clear();
                self.pending_elicitations.clear();
                self.s.stop_active_subagents_on_exit();
                self.s.loading_sessions = false;
                self.s.loading_conversation = false;
                self.s.connection = ConnectionState::Disconnected(message);
                cx.emit(AgyPaneEvent::MetadataChanged);
            }
        }
        cx.notify();
    }

    fn apply_session_update(&mut self, update: SessionUpdate, cx: &mut Context<Self>) {
        // Keep a reader's position when new output arrives while they scroll back.
        let follow = self.stream_scroll.max_offset().height + self.stream_scroll.offset().y
            <= px(2.0)
            && (matches!(
                update,
                SessionUpdate::AgentMessageChunk(_) | SessionUpdate::AgentProgressChunk(_)
            ) || (self
                .s
                .turns
                .last()
                .is_some_and(|turn| turn.activity.is_empty())
                && matches!(
                    update,
                    SessionUpdate::AgentThoughtChunk(_)
                        | SessionUpdate::ToolCall(_)
                        | SessionUpdate::ToolCallDelta(_)
                )));
        match update {
            SessionUpdate::UserMessageChunk(text) => {
                let clean_text = crate::services::agent_instructions::strip_prompt_envelope(&text);
                self.s
                    .reconcile_subagent_message(&clean_text, self.s.loading_conversation);
                if !self.s.loading_conversation {
                    self.sync_tick_timer(cx);
                }
                if self.s.loading_conversation && !clean_text.trim().is_empty() {
                    let id = self.s.next_turn_id;
                    self.s.next_turn_id += 1;
                    if let Some(prev) = self.s.turns.last_mut()
                        && prev.status == TurnStatus::Working
                    {
                        prev.status = TurnStatus::Completed;
                    }
                    self.s
                        .turns
                        .push(ConversationTurn::new(id, clean_text, Vec::new()));
                }
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                if let Some(turn) = self.current_or_last_turn_mut() {
                    if !turn.assistant_text.trim().is_empty() {
                        turn.promote_answer_to_progress();
                    }
                    turn.append_thought(&chunk);
                }
            }
            SessionUpdate::AgentProgressChunk(chunk) => {
                if let Some(turn) = self.current_or_last_turn_mut() {
                    turn.append_progress(&chunk);
                }
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let Some(turn) = self.current_or_last_turn_mut() {
                    turn.assistant_text.push_str(&chunk);
                }
            }
            SessionUpdate::ToolCall(tc) | SessionUpdate::ToolCallDelta(tc) => {
                let is_plan_tool = tc.name == "update_steps"
                    || self.s.plan_tool_call_ids.contains(&tc.tool_call_id);
                if tc.name == "update_steps" {
                    self.s.plan_tool_call_ids.insert(tc.tool_call_id.clone());
                }
                if let Some(steps) = &tc.plan_steps {
                    self.s.plan = steps.clone();
                    self.s.plan_explanation = None;
                }
                self.s
                    .apply_tool_call_subagent(&tc, self.s.loading_conversation);
                if !self.s.loading_conversation {
                    self.sync_tick_timer(cx);
                }
                if !is_plan_tool && let Some(turn) = self.current_or_last_turn_mut() {
                    let is_new_tool = !turn.tool_calls.iter().any(|t| t.id == tc.tool_call_id);
                    if is_new_tool && !turn.assistant_text.trim().is_empty() {
                        turn.promote_answer_to_progress();
                    }
                    turn.upsert_tool(&tc);
                    if self.delegated
                        && (is_new_tool
                            || matches!(
                                tc.status,
                                ToolCallStatus::Completed | ToolCallStatus::Failed
                            ))
                    {
                        cx.emit(AgyPaneEvent::MetadataChanged);
                    }
                }
            }
            SessionUpdate::Plan {
                explanation,
                entries,
            } => {
                self.s.plan_explanation = explanation;
                self.s.plan = entries;
            }
            SessionUpdate::SubagentUpdate(upd) => {
                self.s
                    .apply_subagent_status_update(&upd, self.s.loading_conversation);
                if !self.s.loading_conversation {
                    self.sync_tick_timer(cx);
                }
            }
            SessionUpdate::Notice(msg) => {
                self.s.banner_notice = Some(msg);
            }
            SessionUpdate::AvailableCommands(cmds) => {
                self.s.merge_commands(cmds);
            }
            SessionUpdate::ConfigOptions(opts) => {
                if let Some(m) = opts.iter().find(|o| o.id == "mode") {
                    self.s.current_mode = m.current_value.clone();
                }
                self.s.config_options = opts;
            }
            SessionUpdate::CurrentMode(mode) => {
                self.s.current_mode = mode.clone();
                if let Some(opt) = self.s.config_options.iter_mut().find(|o| o.id == "mode") {
                    opt.current_value = mode;
                }
            }
            SessionUpdate::SessionInfo { title } => {
                if title.is_some() {
                    self.s.session_title = title;
                    cx.emit(AgyPaneEvent::MetadataChanged);
                }
            }
            SessionUpdate::Usage(usage) => {
                self.s.usage = usage;
            }
        }
        if follow {
            self.scroll_to_bottom();
        }
    }

    fn active_turn_mut(&mut self) -> Option<&mut ConversationTurn> {
        let id = self.s.active_turn_id?;
        self.s.turns.iter_mut().find(|t| t.id == id)
    }

    fn current_or_last_turn_mut(&mut self) -> Option<&mut ConversationTurn> {
        if let Some(id) = self.s.active_turn_id {
            return self.s.turns.iter_mut().find(|t| t.id == id);
        }
        self.s.turns.last_mut()
    }

    fn scroll_to_bottom(&self) {
        self.stream_scroll.scroll_to_bottom();
    }

    fn update_composer_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if self.s.is_working() {
            "Queue a follow-up…"
        } else if self.s.turns.is_empty() {
            "Ask anything…  @ files · / commands"
        } else {
            "Ask a follow-up…"
        };
        self.composer_input.update(cx, |inp, cx| {
            inp.set_placeholder(placeholder, window, cx);
        });
    }

    fn needs_tick_timer(&self) -> bool {
        self.s.is_working()
            || (!self.s.loading_conversation
                && self.s.popover == Some(RightPopover::Subagents)
                && self.s.active_subagent_count() > 0)
    }

    fn sync_tick_timer(&mut self, cx: &mut Context<Self>) {
        if !self.needs_tick_timer() {
            self.tick_task = None;
            return;
        }
        if self.tick_task.is_some() {
            return;
        }
        self.tick_task = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = view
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

    pub(super) fn toggle_popover(&mut self, kind: RightPopover, cx: &mut Context<Self>) {
        self.s.composer_menu = None;
        self.s.autocomplete = None;
        self.s.popover = if self.s.popover == Some(kind) {
            None
        } else {
            Some(kind)
        };
        self.sync_tick_timer(cx);
        cx.notify();
    }

    pub(super) fn close_popover(&mut self, cx: &mut Context<Self>) {
        if self.s.popover.take().is_some() {
            self.sync_tick_timer(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_composer_menu(&mut self, menu: ComposerMenu, cx: &mut Context<Self>) {
        self.s.popover = None;
        self.sync_tick_timer(cx);
        self.s.composer_menu = if self.s.composer_menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        self.s.autocomplete = None;
        cx.notify();
    }

    pub(super) fn set_config_option(
        &mut self,
        config_id: &str,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if config_id == "mode" {
            self.s.current_mode = value.clone();
        }
        if let Some(opt) = self
            .s
            .config_options
            .iter_mut()
            .find(|o| o.id == config_id || o.category == config_id)
        {
            opt.current_value = value.clone();
        }
        if let Some(sid) = self.s.session_id.as_deref()
            && let Some(worker) = &self.worker
        {
            worker.set_config_option(sid, config_id, &value);
        }
        cx.notify();
    }

    pub(super) fn toggle_sandbox(&mut self, cx: &mut Context<Self>) {
        self.s.settings.sandbox_enabled = !self.s.settings.sandbox_enabled;
        self.persist_agy_settings(
            "Saved sandbox preference. Restart AGY to apply to this session.",
            cx,
        );
    }

    pub(super) fn toggle_skip_permissions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.s.settings.skip_permissions = !self.s.settings.skip_permissions;
        self.s.settings_notice = Some(if self.s.settings.skip_permissions {
            "Restarting AGY with permission prompts bypassed for this session.".into()
        } else {
            "Restarting AGY with permission prompts restored.".into()
        });
        self.restart_worker(window, cx);
    }

    pub(super) fn add_permission_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.rule_input.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            return;
        }
        let target = match self.s.settings_rule_bucket {
            RuleBucket::Allow => &mut self.s.settings.allow_rules,
            RuleBucket::Ask => &mut self.s.settings.ask_rules,
            RuleBucket::Deny => &mut self.s.settings.deny_rules,
        };
        if !target.contains(&raw) {
            target.push(raw);
        }
        self.rule_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.persist_agy_settings("Permission rule saved to settings.json.", cx);
    }

    pub(super) fn remove_permission_rule(
        &mut self,
        bucket: RuleBucket,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let target = match bucket {
            RuleBucket::Allow => &mut self.s.settings.allow_rules,
            RuleBucket::Ask => &mut self.s.settings.ask_rules,
            RuleBucket::Deny => &mut self.s.settings.deny_rules,
        };
        if index < target.len() {
            target.remove(index);
            self.persist_agy_settings("Permission rule removed.", cx);
        }
    }

    pub(super) fn remove_additional_dir(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.s.settings.additional_dirs.len() {
            self.s.settings.additional_dirs.remove(index);
            self.persist_agy_settings(
                "Removed folder. Restart AGY to apply to the active session.",
                cx,
            );
        }
    }

    fn persist_agy_settings(&mut self, ok_note: &'static str, cx: &mut Context<Self>) {
        let snap = self.s.settings.clone();
        self.s.settings_notice = Some("Saving…".into());
        cx.notify();
        let work = cx
            .background_executor()
            .spawn(async move { agy_settings::save(&snap) });
        cx.spawn(async move |view, cx| {
            let res = work.await;
            let _ = view.update(cx, |v, cx| {
                v.s.settings_notice = Some(match res {
                    Ok(()) => ok_note.into(),
                    Err(e) => e,
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn trigger_login(&mut self, cx: &mut Context<Self>) {
        if let Some(worker) = &self.worker
            && self
                .s
                .agent_info
                .auth_methods
                .iter()
                .any(|m| m.id == "oauth-personal")
        {
            worker.authenticate("oauth-personal");
        }
        match crate::services::agy::spawn_login() {
            Ok(()) => {
                self.s.banner_notice = Some(
                    "Opened Antigravity sign-in in your browser. Click Retry once sign-in finishes."
                        .into(),
                );
            }
            Err(e) => {
                self.s.banner_notice = Some(e);
            }
        }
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
        self.s.paste_counter += 1;
        match context::image_from_clipboard(img, self.s.paste_counter) {
            Ok(att) => {
                self.s.attachments.push(att);
                self.s.banner_notice = None;
                self.s.autocomplete = None;
            }
            Err(e) => {
                self.s.banner_notice = Some(e);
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
                let _ = view.update(cx, |v, cx| {
                    v.apply_loaded_attachments(loaded, cx);
                });
            });
        })
        .detach();
    }

    pub(super) fn pick_additional_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add workspace folder".into()),
        });
        let handle = window.window_handle();
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let _ = handle.update(cx, |_, _, cx| {
                let _ = view.update(cx, |v, cx| {
                    if !v.s.settings.additional_dirs.contains(&dir) {
                        v.s.settings.additional_dirs.push(dir);
                        v.persist_agy_settings(
                            "Folder added. Restart AGY to apply to the active session.",
                            cx,
                        );
                    }
                });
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
                    if !self.s.attachments.contains(&att) {
                        self.s.attachments.push(att);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(err) = last_err {
            self.s.banner_notice = Some(err);
        }
        cx.notify();
    }

    fn on_composer_text_changed(
        &mut self,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.s.composer_menu = None;
        self.s.composer_has_text = !text.trim().is_empty();
        if self.s.suppress_autocomplete_once {
            self.s.suppress_autocomplete_once = false;
            self.s.autocomplete = None;
            cx.notify();
            return;
        }
        if text == "$" {
            let page = crate::services::capabilities::Page::Skills;
            self.composer_input
                .update(cx, |i, cx| i.set_value("", _window, cx));
            self.open_capabilities(page, _window, cx);
            return;
        }
        match detect_autocomplete_trigger(text) {
            Some(('@', start, query)) => {
                self.trigger_file_search(start, query, cx);
            }
            Some(('/', _, query)) => {
                let selected = match &self.s.autocomplete {
                    Some(AutocompleteState::Commands { selected, .. }) => *selected,
                    _ => 0,
                };
                let max_idx = self.s.filtered_commands(&query).len().saturating_sub(1);
                self.s.autocomplete = Some(AutocompleteState::Commands {
                    query,
                    selected: selected.min(max_idx),
                });
            }
            _ => {
                self.s.autocomplete = None;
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
        let existing = match &self.s.autocomplete {
            Some(AutocompleteState::Files { results, .. }) => results.clone(),
            _ => Vec::new(),
        };
        self.s.autocomplete = Some(AutocompleteState::Files {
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
                }) = &mut v.s.autocomplete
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
        let Some(ac) = self.s.autocomplete.clone() else {
            return;
        };
        match ac {
            AutocompleteState::Files { selected, .. } => {
                self.accept_file_candidate(selected, window, cx);
            }
            AutocompleteState::Commands {
                query, selected, ..
            } => {
                let matches = self.s.filtered_commands(&query);
                if let Some(cmd) = matches.get(selected) {
                    let name = cmd.name.clone();
                    self.accept_command_candidate(&name, window, cx);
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
        }) = self.s.autocomplete.take()
        else {
            return;
        };
        let Some(cand) = results.into_iter().nth(index) else {
            return;
        };
        let current = self.composer_input.read(cx).value().to_string();
        let prefix = current.get(..trigger_start).unwrap_or("");
        let next = format!("{prefix}@{} ", cand.relative);
        self.s.suppress_autocomplete_once = true;
        self.composer_input
            .update(cx, |inp, cx| inp.set_value(next, window, cx));
        if let Ok(att) = context::load_file_attachment(&self.workspace, &cand.path)
            && !self.s.attachments.contains(&att)
        {
            self.s.attachments.push(att);
        }
        cx.notify();
    }

    pub(super) fn accept_command_candidate(
        &mut self,
        command_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.s.autocomplete = None;
        match command_name {
            "tools" => {
                self.composer_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
                self.open_capabilities(crate::services::capabilities::Page::Mcp, window, cx);
            }
            "new" => {
                self.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.start_new_chat(window, cx);
            }
            "history" => {
                self.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.open_history(cx);
            }
            "permissions" | "settings" => {
                self.s.settings_permissions = command_name == "permissions";
                self.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.s.popover = Some(RightPopover::Settings);
                cx.notify();
            }
            _ => {
                self.s.suppress_autocomplete_once = true;
                self.composer_input.update(cx, |inp, cx| {
                    inp.set_value(format!("/{command_name} "), window, cx);
                });
                cx.notify();
            }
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

    fn reset_worker_model(&mut self) {
        self.model_setup = ModelSetup::Ready;
        self.pending_worker_option = None;
    }

    pub(super) fn bridge_selection(&self) -> (Option<&str>, Option<&str>) {
        let current = |key| self.s.config_option(key).map(|o| o.current_value.as_str());
        (current("model"), current("thought_level"))
    }

    pub(super) fn bridge_models(&self) -> serde_json::Value {
        use serde_json::json;
        let Some(model) = self.s.config_option("model") else {
            return json!([]);
        };
        let efforts = self.s.config_option("thought_level");
        model
            .options
            .iter()
            .map(|m| {
                let mut entry = json!({ "id": m.value, "label": m.name });
                // ACP only reports effort choices for the active model.
                if m.value == model.current_value {
                    entry["reasoning_efforts"] = json!(
                        efforts
                            .iter()
                            .flat_map(|o| &o.options)
                            .map(|e| &e.value)
                            .collect::<Vec<_>>()
                    );
                }
                entry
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
        let (Some(sid), Some(worker)) = (&self.s.session_id, &self.worker) else {
            return;
        };
        if self.pending_worker_option.is_some() {
            return;
        }
        // Each ACP response replaces the options. Validate effort only after the model settles.
        let settings = [("model", &choice.model), ("thought_level", &choice.effort)];
        for &(key, requested) in &settings {
            let Some(value) = requested else { continue };
            let Some(option) = self
                .s
                .config_option(key)
                .filter(|opt| opt.options.iter().any(|o| o.value == *value))
            else {
                self.model_setup = ModelSetup::Failed("Unsupported AGY model or reasoning_effort.");
                return;
            };
            if option.current_value != *value {
                if worker.set_config_option(sid, &option.id, value) {
                    self.pending_worker_option = Some((option.id.clone(), value.clone()));
                } else {
                    self.model_setup = ModelSetup::Failed("Could not update AGY settings.");
                }
                return;
            }
        }
        self.model_setup = ModelSetup::Ready;
    }

    pub(super) fn bridge_status(&self) -> AgentStatus {
        match self.s.connection {
            ConnectionState::Connecting => return AgentStatus::Starting,
            ConnectionState::AuthRequired(_) | ConnectionState::Disconnected(_) => {
                return AgentStatus::Offline;
            }
            ConnectionState::Ready => {}
        }
        if self.session_start_error
            || self.worker.is_none()
            || self.s.loading_conversation
            || self.outside_project
        {
            return AgentStatus::Offline;
        }
        if self.s.session_id.is_none() || matches!(self.model_setup, ModelSetup::Pending(_)) {
            return AgentStatus::Starting;
        }
        if self.needs_attention() {
            return AgentStatus::NeedsInput;
        }
        if self.is_working() || !self.s.queued.is_empty() {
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
            return Err("AGY tab is not idle.");
        }
        self.dispatch_prompt(message, vec![], w, cx);
        self.s
            .active_turn_id
            .ok_or("Could not send message to AGY.")
    }

    pub(super) fn bridge_active_turn_id(&self) -> Option<u64> {
        self.s.active_turn_id
    }

    pub(super) fn conversation_id(&self) -> Option<&str> {
        self.s.session_id.as_deref()
    }

    pub(super) fn overlay_open(&self) -> bool {
        self.s.popover.is_some()
            || self.s.composer_menu.is_some()
            || self.image_preview.is_some()
            || self.capabilities.is_some()
    }

    pub(super) fn worker_summary(&self) -> Option<(TurnState, Option<String>)> {
        self.s.turns.last().map(Self::turn_summary)
    }

    fn turn_summary(turn: &ConversationTurn) -> (TurnState, Option<String>) {
        let state = match &turn.status {
            TurnStatus::Working => TurnState::Working,
            TurnStatus::NeedsApproval | TurnStatus::NeedsInput => TurnState::NeedsInput,
            TurnStatus::Completed => TurnState::Completed,
            TurnStatus::Paused => TurnState::Stopped,
            TurnStatus::Failed(_) => TurnState::Failed,
        };
        let activity = turn
            .tool_calls
            .iter()
            .rev()
            .find(|tool| {
                matches!(
                    tool.status,
                    ToolCallStatus::Pending | ToolCallStatus::InProgress
                )
            })
            .map(|tool| {
                format!(
                    "{} {}",
                    tool.verb(),
                    tool.title.chars().take(96).collect::<String>()
                )
            });
        (state, activity)
    }

    fn turn_snapshot(turn: &ConversationTurn) -> TurnSnapshot {
        let (status, error) = match &turn.status {
            TurnStatus::Working => (TurnState::Working, None),
            TurnStatus::NeedsApproval | TurnStatus::NeedsInput => (TurnState::NeedsInput, None),
            TurnStatus::Completed => (TurnState::Completed, None),
            TurnStatus::Paused => (TurnState::Stopped, None),
            TurnStatus::Failed(msg) => (TurnState::Failed, Some(msg.clone())),
        };
        TurnSnapshot {
            id: turn.id,
            status,
            prompt: turn.user_text.clone(),
            reply: turn.assistant_text.clone(),
            error,
        }
    }

    pub(super) fn bridge_turn(&self, turn_id: u64) -> Option<TurnSnapshot> {
        self.s
            .turns
            .iter()
            .find(|t| t.id == turn_id)
            .map(Self::turn_snapshot)
    }

    pub(super) fn bridge_last_turn(&self) -> Option<TurnSnapshot> {
        self.s.turns.last().map(Self::turn_snapshot)
    }

    pub(super) fn bridge_recent_turns(&self, limit: usize) -> Vec<TurnSnapshot> {
        let start = self.s.turns.len().saturating_sub(limit);
        self.s.turns[start..]
            .iter()
            .map(Self::turn_snapshot)
            .collect()
    }

    pub(super) fn bridge_turn_count(&self) -> usize {
        self.s.turns.len()
    }

    pub(super) fn bridge_stop(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_working() {
            return false;
        }
        self.cancel_active_turn(cx);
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
        self.s.composer_menu = None;
        self.s.autocomplete = None;
        self.s.popover = None;
        let source = Source {
            servers: self.servers.clone(),
            provider: Provider::Agy,
            cwd: self.workspace.clone(),
            in_pane: true,
            client: None,
            commands: self
                .s
                .commands
                .iter()
                .map(|c| (c.name.clone(), c.description.clone()))
                .collect(),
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

                    v.servers = servers;
                    v.s.banner_notice =
                        Some("MCP changes apply when you start or resume a chat.".into());
                }
                Choice::Use(Action::Insert(token, _)) => {
                    let draft = v.composer_input.read(cx).value().to_string();

                    let next = format!("{token} {draft}");
                    v.s.suppress_autocomplete_once = true;
                    v.composer_input
                        .update(cx, |i, cx| i.set_value(next, w, cx));
                }
                Choice::Use(Action::Agent(name)) => {
                    if v.s.is_working() || v.s.loading_conversation || !v.s.queued.is_empty() {
                        v.s.banner_notice =
                            Some("Finish the current turn before switching agents.".into());
                    } else {
                        v.custom_agent = (!name.is_empty()).then(|| name.clone());
                        v.restart_worker(w, cx);
                    }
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
        let raw = self.composer_input.read(cx).value().to_string();
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() && self.s.attachments.is_empty() {
            return;
        }
        // Handle local pane slash commands directly.
        match trimmed.as_str() {
            "/tools" => {
                self.composer_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
                self.open_capabilities(crate::services::capabilities::Page::Mcp, window, cx);
                return;
            }
            "/new" => {
                self.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.start_new_chat(window, cx);
                return;
            }
            "/history" => {
                self.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.open_history(cx);
                return;
            }
            "/permissions" | "/settings" => {
                self.s.settings_permissions = trimmed == "/permissions";
                self.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.s.popover = Some(RightPopover::Settings);
                cx.notify();
                return;
            }
            _ => {}
        }

        if !self.s.is_working()
            && (self.s.session_id.is_none()
                || self.worker.is_none()
                || self.s.loading_conversation
                || self.s.connection != ConnectionState::Ready)
        {
            self.s.banner_notice =
                Some("Antigravity is not ready. Your draft is still here.".into());
            cx.notify();
            return;
        }
        let attachments = std::mem::take(&mut self.s.attachments);
        self.s.suppress_autocomplete_once = true;
        self.composer_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.s.composer_has_text = false;
        self.s.autocomplete = None;
        self.s.composer_menu = None;

        if self.s.is_working() {
            self.s.queued.push(QueuedPrompt {
                text: trimmed,
                attachments,
            });
            cx.notify();
            return;
        }
        self.dispatch_prompt(trimmed, attachments, window, cx);
    }

    fn dispatch_prompt(
        &mut self,
        text: String,
        attachments: Vec<ContextAttachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sid) = self.s.session_id.clone() else {
            self.s.banner_notice =
                Some("Waiting for Antigravity session to connect. Try again in a moment.".into());
            cx.notify();
            return;
        };
        let Some(worker) = &self.worker else {
            self.s.banner_notice = Some("Antigravity CLI is disconnected.".into());
            cx.notify();
            return;
        };

        let mut blocks = match context::build_prompt_blocks(&self.workspace, &text, &attachments) {
            Ok(b) => b,
            Err(e) => {
                self.s.banner_notice = Some(e);
                cx.notify();
                return;
            }
        };

        let composed_instructions =
            crate::services::agent_instructions::AgentInstructions::global(cx)
                .compose_for_workspace(&self.workspace);
        if let Some(composed) = composed_instructions.as_deref()
            && self.injected_instructions.as_deref() != Some(composed)
        {
            blocks.insert(
                0,
                crate::services::agy::protocol::PromptBlock::Text(
                    crate::services::agent_instructions::format_prompt_envelope(composed),
                ),
            );
        }

        let turn_id = self.s.next_turn_id;
        if !worker.send_prompt(&sid, turn_id, blocks) {
            self.s.banner_notice =
                Some("Antigravity disconnected. Reconnect and try again.".into());
            cx.notify();
            return;
        }
        if composed_instructions.is_some() {
            self.injected_instructions = composed_instructions;
        }
        self.s.next_turn_id += 1;
        self.s.viewing_history = false;
        self.s.banner_notice = None;
        self.s.active_turn_id = Some(turn_id);
        self.s
            .turns
            .push(ConversationTurn::new(turn_id, text, attachments));
        self.update_composer_placeholder(window, cx);
        self.sync_tick_timer(cx);
        self.scroll_to_bottom();
        cx.emit(AgyPaneEvent::MetadataChanged);
        cx.notify();
    }

    pub(super) fn cancel_active_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(sid) = self.s.session_id.as_deref()
            && let Some(worker) = &self.worker
        {
            worker.cancel_session(sid);
        }
        // Also cancel any pending permission/elicitation requests so the agent can unwind cleanly.
        self.cancel_pending_interactive_requests();
        cx.emit(AgyPaneEvent::MetadataChanged);
        cx.notify();
    }

    fn respond_permission(
        &mut self,
        request_index: usize,
        outcome: PermissionOutcome,
        cx: &mut Context<Self>,
    ) {
        if request_index >= self.s.pending_permissions.len() {
            return;
        }
        let req = self.s.pending_permissions.remove(request_index);
        if let Some(worker) = &self.worker {
            worker.respond_permission(&req.request_id, &outcome);
        }
        self.sync_turn_attention_status();
        cx.emit(AgyPaneEvent::MetadataChanged);
        cx.notify();
    }

    fn open_history(&mut self, cx: &mut Context<Self>) {
        self.s.viewing_history = true;
        self.s.popover = None;
        self.sync_tick_timer(cx);
        if let Some(worker) = &self.worker {
            let cwd = (!self.s.show_all_conversations).then_some(self.workspace.as_path());
            worker.list_sessions(cwd);
        }
        cx.notify();
    }

    fn open_session(&mut self, session_id: String, title: String, cx: &mut Context<Self>) {
        self.cancel_pending_interactive_requests();
        if let Some(old_id) = self.s.session_id.take()
            && old_id != session_id
            && let Some(worker) = &self.worker
        {
            worker.close_session(&old_id);
        }
        self.reset_worker_model();
        self.chat_generation = self.chat_generation.wrapping_add(1);
        self.injected_instructions = None;
        self.session_start_error = false;
        let sessions = if self.s.show_all_conversations {
            &self.s.all_sessions
        } else {
            &self.s.project_sessions
        };
        self.outside_project = !sessions.iter().any(|s| {
            s.session_id == session_id
                && ((!self.s.show_all_conversations && s.cwd.is_empty())
                    || crate::services::paths::same_path(
                        std::path::Path::new(&s.cwd),
                        &self.workspace,
                    ))
        });
        self.s.reset_conversation();
        self.tick_task = None;
        self.s.session_id = Some(session_id.clone());
        self.s.session_title = Some(title);
        self.s.loading_conversation = true;
        self.s.viewing_history = false;
        let servers = self.all_mcp_servers();
        if let Some(worker) = &self.worker {
            worker.load_session(session_id, &self.workspace, &servers);
        }
        cx.emit(AgyPaneEvent::MetadataChanged);
        cx.notify();
    }

    fn toggle_all_conversations(&mut self, cx: &mut Context<Self>) {
        self.s.show_all_conversations = !self.s.show_all_conversations;
        self.s.loading_sessions = true;
        if let Some(worker) = &self.worker {
            if self.s.show_all_conversations {
                worker.list_sessions(None);
            } else {
                worker.list_sessions(Some(self.workspace.as_path()));
            }
        }
        cx.notify();
    }

    fn open_workspace_path(&self, rel: &str, cx: &mut Context<Self>) {
        let p = PathBuf::from(rel);
        let target = if p.is_absolute() {
            p
        } else {
            self.workspace.join(rel)
        };
        cx.emit(AgyPaneEvent::OpenFile(target));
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
            self.s.viewing_history = true;
            self.s.search_open = true;
            self.s.composer_menu = None;
            self.s.popover = None;
            self.sync_tick_timer(cx);
            self.history_search
                .update(cx, |inp, cx| inp.focus(window, cx));
            cx.stop_propagation();
            cx.notify();
        } else if e.keystroke.key == "escape"
            && (self.s.popover.is_some() || self.s.composer_menu.is_some())
        {
            self.s.popover = None;
            self.s.composer_menu = None;
            self.sync_tick_timer(cx);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn render_history_landing(&self, cx: &mut Context<Self>) -> Div {
        let visible = self.s.visible_sessions();
        let showing_all = self.s.show_all_conversations;
        let heading = if showing_all {
            "All conversations"
        } else {
            "Recent conversations"
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .justify_center()
            .overflow_hidden()
            .px(px(24.0))
            .py(px(24.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .max_h_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .flex_1()
                            .max_w(px(720.0))
                            .min_w_0()
                            .min_h_0()
                            .max_h_full()
                            .flex()
                            .flex_col()
                            .gap(px(18.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(icon_svg("icons/antigravity.svg", 22.0, theme::focus()))
                                    .child(
                                        div()
                                            .font_family(chrome::HEADING_FONT)
                                            .text_size(px(28.0))
                                            .line_height(px(32.0))
                                            .text_color(theme::bone())
                                            .child("Antigravity"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(!self.s.turns.is_empty(), |row| {
                                        row.child(
                                            button(
                                                "agy-back-to-chat",
                                                "Back to chat",
                                                ButtonVariant::Quiet,
                                                26.0,
                                                10.0,
                                                true,
                                            )
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.s.viewing_history = false;
                                                cx.notify();
                                            })),
                                        )
                                    })
                                    .child(
                                        icon_button(
                                            "agy-landing-settings",
                                            "icons/cog.svg",
                                            14.0,
                                            26.0,
                                            true,
                                        )
                                        .tooltip(text_tooltip("Antigravity settings & permissions"))
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.toggle_popover(RightPopover::Settings, cx);
                                        })),
                                    ),
                            ),
                    )
                    .when_some(self.render_connection_card(cx), |col, card| col.child(card))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(px(14.5))
                                    .text_color(theme::bone())
                                    .child(heading),
                            )
                            .child(if self.s.search_open {
                                div()
                                    .w(px(230.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.history_search)
                                                .h(px(26.0))
                                                .text_size(px(12.0))
                                                .cleanable(true),
                                        ),
                                    )
                                    .child(
                                        icon_button(
                                            "agy-search-close",
                                            "icons/close.svg",
                                            12.0,
                                            24.0,
                                            true,
                                        )
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            v.s.search_open = false;
                                            v.s.search_query.clear();
                                            v.history_search
                                                .update(cx, |i, cx| i.set_value("", w, cx));
                                            cx.notify();
                                        })),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .id("agy-search-history-btn")
                                    .h(px(26.0))
                                    .px(px(8.0))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .text_color(theme::ash())
                                    .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.s.search_open = true;
                                        v.history_search.update(cx, |i, cx| i.focus(w, cx));
                                        cx.notify();
                                    }))
                                    .child(icon_svg("icons/search.svg", 13.0, theme::ash()))
                                    .child("Search history")
                                    .child(
                                        div()
                                            .px(px(5.0))
                                            .h(px(18.0))
                                            .rounded(px(4.0))
                                            .bg(theme::floor())
                                            .border_1()
                                            .border_color(theme::edge())
                                            .flex()
                                            .items_center()
                                            .font_family(theme::mono())
                                            .text_size(px(10.5))
                                            .text_color(theme::ash())
                                            .child("Ctrl K"),
                                    )
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .id("agy-history-list")
                            .debug_selector(|| "agy-history".into())
                            .min_h_0()
                            .track_scroll(&self.history_scroll)
                            .max_h(px(300.0))
                            .overflow_y_scroll()
                            .border_t_1()
                            .border_color(theme::edge_soft())
                            .flex()
                            .flex_col()
                            .when(self.s.loading_sessions && visible.is_empty(), |l| {
                                l.child(
                                    div()
                                        .py(px(18.0))
                                        .text_size(px(12.5))
                                        .text_color(theme::ash())
                                        .child("Loading conversations…"),
                                )
                            })
                            .when(!self.s.loading_sessions && visible.is_empty(), |l| {
                                l.child(
                                    div()
                                        .py(px(18.0))
                                        .text_size(px(12.5))
                                        .text_color(theme::ash())
                                        .child(if self.s.search_query.is_empty() {
                                            "No recent conversations in this project yet. Start a new one below."
                                        } else {
                                            "No conversations match your search."
                                        }),
                                )
                            })
                            .children(visible.into_iter().take(if showing_all { 20 } else { 8 }).enumerate().map(
                                |(i, sess)| {
                                    let sid = sess.session_id.clone();
                                    let title = sess.title.clone();
                                    let subtitle = (showing_all && !sess.cwd.is_empty())
                                        .then(|| sess.cwd.clone());
                                    let when = format_relative_time(&sess.updated_at);
                                    div()
                                        .id(("agy-hist-row", i))
                                        .flex_shrink_0()
                                        .py(px(10.0))
                                        .px(px(8.0))
                                        .rounded(px(6.0))
                                        .border_b_1()
                                        .border_color(theme::tint(theme::edge(), 0.4))
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme::panel_hover()))
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.open_session(sid.clone(), title.clone(), cx);
                                        }))
                                        .child(icon_svg("icons/history.svg", 13.5, theme::git_ignored()))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_size(px(13.5))
                                                        .text_color(theme::bone())
                                                        .child(sess.title.clone()),
                                                )
                                                .when_some(subtitle, |col, path| {
                                                    col.child(
                                                        detail_text(path)
                                                            .truncate()
                                                            .text_color(theme::git_ignored()),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    detail_text(when)
                                                        .text_color(theme::git_ignored()),
                                                )
                                                .child(icon_svg(
                                                    "icons/chevron-right.svg",
                                                    13.0,
                                                    theme::git_ignored(),
                                                )),
                                        )
                                },
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .justify_end()
                            .child(
                                div()
                                    .id("agy-toggle-all-convs")
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::focus())
                                    .hover(|s| s.bg(theme::panel_hover()))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.toggle_all_conversations(cx);
                                    }))
                                    .child(if showing_all {
                                        "← Project conversations"
                                    } else {
                                        "All conversations →"
                                    }),
                            ),
                    ),
                ),
            )
    }

    fn render_connection_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.s.connection {
            ConnectionState::Connecting | ConnectionState::Ready => None,
            ConnectionState::AuthRequired(msg) => Some(
                div()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .bg(theme::floor())
                    .border_1()
                    .border_color(theme::modified())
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
                                    .text_color(theme::bone())
                                    .child("Sign in to Antigravity"),
                            )
                            .child(detail_text(msg.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                button(
                                    "agy-auth-signin",
                                    "Sign in",
                                    ButtonVariant::Primary,
                                    28.0,
                                    12.0,
                                    true,
                                )
                                .on_click(cx.listener(|v, _, _, cx| v.trigger_login(cx))),
                            )
                            .child(
                                button(
                                    "agy-auth-retry",
                                    "Retry",
                                    ButtonVariant::Secondary,
                                    28.0,
                                    10.0,
                                    true,
                                )
                                .on_click(cx.listener(|v, _, w, cx| v.restart_worker(w, cx))),
                            ),
                    )
                    .into_any_element(),
            ),
            ConnectionState::Disconnected(msg) => Some(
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
                                    .child("Antigravity CLI unavailable"),
                            )
                            .child(detail_text(msg.clone())),
                    )
                    .child(
                        button(
                            "agy-reconnect",
                            "Reconnect",
                            ButtonVariant::Secondary,
                            28.0,
                            12.0,
                            true,
                        )
                        .on_click(cx.listener(|v, _, w, cx| v.restart_worker(w, cx))),
                    )
                    .into_any_element(),
            ),
        }
    }

    fn render_conversation_header(&self, cx: &mut Context<Self>) -> Div {
        let has_turns = !self.s.turns.is_empty();
        let title = if has_turns || self.s.session_title.is_some() {
            self.s.tab_title()
        } else {
            "New chat".to_owned()
        };
        let (done, total, _) = self.s.plan_counts();
        let sub_counts = self.s.subagent_counts();
        let tasks_open = self.s.popover == Some(RightPopover::Tasks);
        let subs_open = self.s.popover == Some(RightPopover::Subagents);
        let settings_open = self.s.popover == Some(RightPopover::Settings);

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
                                    "agy-hdr-back",
                                    "icons/chevron-left.svg",
                                    "Back",
                                    cx.listener(|v, _, _, cx| v.open_history(cx)),
                                )
                                .debug_selector(|| "agy-hdr-back".into())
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
                    .when(has_turns, |row| {
                        row.child(
                            header_action_btn(
                                "agy-hdr-new",
                                "icons/plus.svg",
                                "New chat",
                                cx.listener(|v, _, w, cx| v.start_new_chat(w, cx)),
                            )
                            .debug_selector(|| "agy-hdr-new".into())
                            .tooltip(text_tooltip("Start a fresh conversation")),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(total > 0, |row| {
                        row.child(agent_ui::rail_pill(
                            "agy-pill-tasks",
                            "icons/checklist.svg",
                            format!("Tasks {done}/{total}"),
                            tasks_open,
                            done < total,
                            None,
                            cx.listener(|v, _, _, cx| v.toggle_popover(RightPopover::Tasks, cx)),
                        ))
                    })
                    .when(sub_counts.total > 0, |row| {
                        let (sub_label, status_dot) = agent_ui::subagents_pill_meta(sub_counts);
                        row.child(
                            agent_ui::rail_pill(
                                "agy-pill-subagents",
                                "icons/agent-nodes.svg",
                                sub_label,
                                subs_open,
                                sub_counts.active > 0,
                                status_dot,
                                cx.listener(|v, _, _, cx| {
                                    v.toggle_popover(RightPopover::Subagents, cx);
                                }),
                            )
                            .debug_selector(|| "agy-pill-subagents".into())
                            .tooltip(text_tooltip(sub_counts.summary_text())),
                        )
                    })
                    .child(
                        icon_button("agy-hdr-settings", "icons/cog.svg", 14.0, 26.0, true)
                            .when(settings_open, |b| b.bg(theme::selection()))
                            .tooltip(text_tooltip("Antigravity settings & permissions"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.toggle_popover(RightPopover::Settings, cx);
                            })),
                    ),
            )
    }

    fn render_conversation_stream(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let scrolled_up = !self.s.turns.is_empty()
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
                    .id("agy-stream")
                    .debug_selector(|| "agy-stream".into())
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
                        // Start at the reading width and let the row shrink it for narrow panes.
                        // With a zero flex basis and max_w, wide code blocks can make Taffy
                        // reserve the height of text wrapped at a much smaller width.
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .debug_selector(|| "agy-stream-content".into())
                                    .w(px(820.0))
                                    .min_w_0()
                                    .pb(px(20.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(28.0))
                                    .when_some(self.render_connection_card(cx), |col, card| {
                                        col.child(card)
                                    })
                                    .when(
                                        self.s.loading_conversation && self.s.turns.is_empty(),
                                        |col| {
                                            col.child(
                                                div()
                                                    .py(px(24.0))
                                                    .text_size(px(13.0))
                                                    .text_color(theme::ash())
                                                    .child("Loading conversation transcript…"),
                                            )
                                        },
                                    )
                                    .when(
                                        !self.s.loading_conversation && self.s.turns.is_empty(),
                                        |col| {
                                            col.child(
                                                div()
                                                    .py(px(72.0))
                                                    .flex()
                                                    .flex_col()
                                                    .items_center()
                                                    .gap(px(10.0))
                                                    .child(icon_svg(
                                                        "icons/antigravity.svg",
                                                        24.0,
                                                        theme::focus(),
                                                    ))
                                                    .child(
                                                        div()
                                                            .font_family(chrome::HEADING_FONT)
                                                            .text_size(px(26.0))
                                                            .line_height(px(30.0))
                                                            .text_color(theme::bone())
                                                            .child("Start a new conversation"),
                                                    )
                                                    .child(
                                                        detail_text(
                                                            "Reference files with @, run / commands, or paste images with Ctrl+V.",
                                                        )
                                                        .text_color(theme::git_ignored()),
                                                    ),
                                            )
                                        },
                                    )
                                    .children(
                                        self.s
                                            .turns
                                            .iter()
                                            .enumerate()
                                            .map(|(idx, turn)| {
                                                self.render_turn(idx, turn, window, cx)
                                            }),
                                    )
                                    .children(
                                        self.s
                                            .pending_permissions
                                            .iter()
                                            .enumerate()
                                            .map(|(idx, req)| {
                                                self.render_permission_card(idx, req, cx)
                                            }),
                                    )
                                    .when(!self.s.queued.is_empty(), |col| {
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
                                                    self.s.queued.len()
                                                )))
                                                .children(self.s.queued.iter().enumerate().map(
                                                    |(qi, q)| {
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
                                                                    .child(q.text.clone()),
                                                            )
                                                            .child(
                                                                icon_button(
                                                                    ("agy-q-rm", qi),
                                                                    "icons/close.svg",
                                                                    11.0,
                                                                    20.0,
                                                                    true,
                                                                )
                                                                .on_click(cx.listener(
                                                                    move |v, _, _, cx| {
                                                                        if qi < v.s.queued.len() {
                                                                            v.s.queued.remove(qi);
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
                    div()
                        .absolute()
                        .bottom(px(12.0))
                        .right(px(20.0))
                        .child(
                            div()
                                .id("agy-scroll-bottom")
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
                                    v.scroll_to_bottom();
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
        turn: &ConversationTurn,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_running = matches!(
            turn.status,
            TurnStatus::Working | TurnStatus::NeedsApproval | TurnStatus::NeedsInput
        );
        let status_row = match &turn.status {
            TurnStatus::Working => Some(("Working", theme::ash())),
            TurnStatus::NeedsApproval => Some(("Needs approval", theme::modified())),
            TurnStatus::NeedsInput => Some(("Needs input", theme::focus())),
            TurnStatus::Paused => Some(("Paused", theme::ash())),
            TurnStatus::Failed(_) => Some(("Failed", theme::error())),
            TurnStatus::Completed => None,
        };
        let duration = (is_running || turn.elapsed_secs.is_some())
            .then(|| format_duration(turn.elapsed_secs()));
        let live_step = is_running
            .then(|| agent_ui::active_plan_step_summary(&self.s.plan))
            .flatten();
        let fallback_answer = (!is_running && turn.assistant_text.is_empty())
            .then(|| turn.latest_progress().map(str::to_owned))
            .flatten();
        let displayed_answer = if !turn.assistant_text.is_empty() {
            Some(turn.assistant_text.as_str())
        } else {
            fallback_answer.as_deref()
        };
        let copy_target = CopyTarget::Turn(turn.id);
        let copied = self.s.active_copy.as_ref() == Some(&copy_target);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .min_w_0()
            .flex_shrink_0()
            .child(
                // Align via a horizontal flex row so Taffy clamps the bubble's
                // max_w before measuring its wrapped prose height.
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
                                    Some(turn.id),
                                    cx,
                                ))
                            })
                            .when(!turn.user_text.is_empty(), |bubble| {
                                let text = gpui::StyledText::new(turn.user_text.clone());
                                #[cfg(test)]
                                tests::record_layout(cx, turn.id, None, &text);
                                bubble.child(
                                    markdown::prose(cx)
                                        .debug_selector(|| format!("agy-question-{}", turn.id))
                                        .child(text),
                                )
                            }),
                    ),
            )
            // Assistant response block (no repeated "Antigravity" header or edit/git footer).
            .child(
                div()
                    .debug_selector(|| format!("agy-answer-{}", turn.id))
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
                                        ("agy-live-step", turn.id),
                                        step_summary,
                                        cx.listener(|v, _, _, cx| {
                                            v.toggle_popover(RightPopover::Tasks, cx);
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
                    // Assistant markdown body
                    .when_some(displayed_answer, |block, body| {
                        block.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .children(markdown::render_markdown(turn.id, body, self, cx)),
                        )
                    })
                    // Failure message
                    .when_some(
                        match &turn.status {
                            TurnStatus::Failed(err) => Some(err.clone()),
                            _ => None,
                        },
                        |block, err| {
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
                        },
                    )
                    .when(!is_running && displayed_answer.is_some(), |block| {
                        let fg = if copied {
                            theme::success()
                        } else {
                            theme::git_ignored()
                        };
                        block.child(
                            div().pt(px(2.0)).flex().items_center().child(
                                div()
                                    .id(("agy-copy-resp", turn.id))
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
                                        if let Some(t) = v.s.turns.get(turn_idx) {
                                            let text = if !t.assistant_text.is_empty() {
                                                t.assistant_text.clone()
                                            } else {
                                                t.latest_progress().unwrap_or_default().to_owned()
                                            };
                                            let target = CopyTarget::Turn(t.id);
                                            v.copy_text(target, text, cx);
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
        turn: &ConversationTurn,
        duration: Option<String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = turn.activity_expanded;
        let count = turn.tool_calls.len();
        let failed = turn
            .tool_calls
            .iter()
            .filter(|tc| tc.status == ToolCallStatus::Failed)
            .count();
        let has_notes = turn.activity.iter().any(|item| match item {
            state::Activity::Thought(t) | state::Activity::Progress(t) => !t.trim().is_empty(),
            state::Activity::Tool(_) => false,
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
                    .id(("agy-activity-toggle", turn.id))
                    .debug_selector(|| format!("agy-activity-toggle-{}", turn.id))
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
                        if let Some(t) = v.s.turns.get_mut(turn_idx) {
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
                        .id(("agy-activity", turn.id))
                        .debug_selector(|| format!("agy-activity-{}", turn.id))
                        .max_h(px(224.0))
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        // GPUI bubbles wheel events even when the nested viewport is at its limit.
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
                                state::Activity::Thought(text) => {
                                    let text = text.trim();
                                    (!text.is_empty()).then(|| {
                                        markdown::render_thought_markdown(turn.id, text, self, cx)
                                            .into_any_element()
                                    })
                                }
                                state::Activity::Progress(text) => {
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
                                state::Activity::Tool(index) => {
                                    turn.tool_calls.get(*index).map(|tc| {
                                        self.render_tool_row(turn_idx, turn, *index, tc, cx)
                                            .into_any_element()
                                    })
                                }
                            }
                        })),
                )
            })
    }

    fn render_tool_row(
        &self,
        turn_idx: usize,
        turn: &ConversationTurn,
        tool_idx: usize,
        tc: &state::ToolCallEntry,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::services::agy::protocol::EditLine;

        let (glyph, color) = match tc.status {
            ToolCallStatus::Completed => ("✓", theme::success()),
            ToolCallStatus::Failed => ("✕", theme::error()),
            ToolCallStatus::Pending | ToolCallStatus::InProgress => ("◌", theme::focus()),
        };
        let right_label = tc
            .test_summary
            .as_ref()
            .and_then(|ts| ts.failed_name.clone())
            .or_else(|| {
                (turn.elapsed_secs.is_some() || self.s.active_turn_id == Some(turn.id))
                    .then(|| format_duration(tc.elapsed_secs()))
            });
        let edit_diff = tc
            .edit
            .as_ref()
            .filter(|e| e.added + e.removed > 0)
            .map(|e| (e.added, e.removed));
        let has_edit_preview = tc.edit.as_ref().is_some_and(|e| !e.preview.is_empty());
        let is_expanded = turn.expanded_tool_ids.contains(&tc.id);
        let tc_id = tc.id.clone();
        let open_file = tc.locations.first().cloned();
        let has_output = tc.output_preview.is_some() || has_edit_preview;

        div()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id(("agy-tool-row", turn.id.wrapping_mul(1000) + tool_idx as u64))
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
                            if let Some(t) = v.s.turns.get_mut(turn_idx) {
                                if !t.expanded_tool_ids.remove(&tc_id) {
                                    t.expanded_tool_ids.insert(tc_id.clone());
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
                                    .text_color(if tc.status == ToolCallStatus::Failed {
                                        theme::error()
                                    } else {
                                        theme::ash()
                                    })
                                    .flex_shrink_0()
                                    .child(tc.verb()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme::mono())
                                    .text_size(px(11.5))
                                    .text_color(theme::git_ignored())
                                    .child(tc.title.clone()),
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
                col.when_some(tc.output_preview.clone(), |c, out| {
                    c.child(
                        div()
                            .id(("agy-tool-out", turn.id.wrapping_mul(1000) + tool_idx as u64))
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
                .when(tc.output_preview.is_none() && has_edit_preview, |c| {
                    let Some(edit) = &tc.edit else { return c };
                    let path = edit.path.clone();
                    c.child(
                        div()
                            .id((
                                "agy-tool-diff",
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
                                        "agy-tool-diff-open",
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
                            .children(edit.preview.iter().map(|line| {
                                let (sign, text, bg) = match line {
                                    EditLine::Added(text) => ("+", text, theme::diff_added()),
                                    EditLine::Removed(text) => ("−", text, theme::diff_removed()),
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

    fn render_permission_card(
        &self,
        req_idx: usize,
        req: &PermissionRequest,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(("agy-perm-card", req_idx))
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
                            .child(format!("Permission required · {}", req.tool_name)),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(theme::ash())
                    .child(req.title.clone()),
            )
            .when_some(req.detail.clone(), |card, detail| {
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
                        .child(detail),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(req.options.iter().enumerate().map(|(oi, opt)| {
                        let variant = match opt.kind {
                            PermissionOptionKind::AllowOnce => ButtonVariant::Primary,
                            PermissionOptionKind::RejectOnce
                            | PermissionOptionKind::RejectAlways => ButtonVariant::Danger,
                            _ => ButtonVariant::Secondary,
                        };
                        let opt_id = opt.option_id.clone();
                        button(
                            ("agy-perm-opt", req_idx * 16 + oi),
                            opt.name.clone(),
                            variant,
                            28.0,
                            12.0,
                            true,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.respond_permission(
                                req_idx,
                                PermissionOutcome::Selected(opt_id.clone()),
                                cx,
                            );
                        }))
                    }))
                    .when(req.options.is_empty(), |row| {
                        row.child(
                            button(
                                ("agy-perm-cancel", req_idx),
                                "Cancel",
                                ButtonVariant::Danger,
                                28.0,
                                12.0,
                                true,
                            )
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    v.respond_permission(req_idx, PermissionOutcome::Cancelled, cx);
                                },
                            )),
                        )
                    }),
            )
    }
}

impl Render for AgyPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_history = self.s.viewing_history;
        div()
            .id("agy-pane")
            .overflow_hidden()
            .whitespace_normal()
            .key_context("AgyPane")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .min_w_0()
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
            .when_some(self.s.banner_notice.clone(), |root, note| {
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
                            icon_button("agy-notice-close", "icons/close.svg", 11.0, 20.0, true)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.s.banner_notice = None;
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
                self.render_conversation_stream(window, cx)
                    .into_any_element()
            })
            .when(!show_history, |root| {
                root.when_some(
                    agent_ui::render_docked_prompts(&self.pending_elicitations, self, cx),
                    |root, tray| root.child(tray),
                )
            })
            .child(self.render_composer(window, cx))
            .when_some(self.render_right_popover(window, cx), |root, pop| {
                root.child(pop)
            })
            .when_some(self.capabilities.as_ref(), |root, (sheet, _)| {
                root.child(sheet.clone())
            })
            .when_some(self.image_preview.as_ref(), |root, (label, image)| {
                root.child(self.render_image_preview(label, image, cx))
            })
    }
}

fn question_bubble(turn: &ConversationTurn, window: &Window, cx: &gpui::App) -> Div {
    let font = crate::services::terminal_font::AgentFont::global(cx);
    // Use a definite border-box width. Measuring a shrink-to-fit child of the
    // scroll container can otherwise leave just the padding around a zero-width line.
    let text = &turn.user_text;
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
        .debug_selector(|| format!("agy-bubble-{}", turn.id))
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
        .cursor_pointer()
        .tab_index(0)
        .text_size(px(12.5))
        .text_color(theme::ash())
        .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
        .focus_visible(|s| s.border_1().border_color(theme::focus()))
        .on_click(on_click)
        .child(icon_svg(icon, 13.0, theme::ash()))
        .child(label)
}
