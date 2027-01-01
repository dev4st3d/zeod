//! Adjustable workspace terminal panel backed by a real operating-system PTY.

use std::{
    ops::Range,
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, AnyWindowHandle, Bounds, ClipboardItem, Context, Corner, CursorStyle, Div,
    ElementId, Entity, EventEmitter, FocusHandle, IntoElement, KeyDownEvent, Keystroke,
    MouseButton, Pixels, Point, Render, Rgba, SharedString, Stateful, Subscription, Svg, Task,
    Window, anchored, deferred, div, prelude::*, px,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, PopupMenu},
};

use super::controls::{
    FocusVisible, OnClickIf, action_button, check_mark, deferred_menu_item, hover_label,
    icon_button, icon_svg, lazy_tooltip, menu_item, pane_placeholder, popup_shell, text_tooltip,
};
use super::{
    agy::{AgyPane, AgyPaneEvent},
    codex::{self, CodexPane, CodexPaneEvent},
    file_editor::{FileEditor, FileEditorEvent},
    image_viewer::{ImageViewer, ImageViewerEvent},
    terminal_manager::attention_mark,
};
use crate::services::{
    keymap::{Keymap, Shortcut},
    paths::{same_path, without_windows_verbatim_prefix},
    project_git::{DiffContent, ReviewAction, ReviewFile},
    terminal::{TerminalEvent, TerminalSize, TerminalWorker},
    terminal_engine::{MouseButton as EngineMouseButton, TerminalEngine},
    terminal_grid::{self, SHAPES, TerminalGrid},
    terminal_links::ResolvedLink,
    terminal_shell::{self, TerminalShell},
    terminal_workspace::{MAX_TERMINAL_TABS, sanitize_tab_title, selection_after_removal},
};
use crate::theme::{self, terminal_manager as chrome};

mod agent_bridge;
mod diff;
mod element;
mod grid;
mod input;
mod snap;
mod team;

use diff::DiffView;
use element::{TerminalElement, TerminalGeometry, TerminalRenderCache};

const OUTPUT_BATCH_INTERVAL: Duration = Duration::from_millis(8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TerminalPanelEvent {
    CloseRequested,
    LayoutChanged,
    ContentChanged,
    FilesSaved,
    Review {
        file: ReviewFile,
        action: ReviewAction,
    },
}

/// Single-pass summary of terminal tabs for project chrome and tooltips.
#[derive(Clone, Copy, Default)]
pub(crate) struct TerminalSummary {
    pub(crate) count: usize,
    pub(crate) exited: usize,
    pub(crate) failed: usize,
    pub(crate) attention: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TerminalStatus {
    Dormant,
    Starting,
    Running,
    Exited(u32),
    Failed(String),
}

impl TerminalStatus {
    fn is_running(&self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }

    fn label(&self) -> SharedString {
        match self {
            Self::Dormant => SharedString::new_static("Ready"),
            Self::Starting => SharedString::new_static("Starting…"),
            Self::Running => SharedString::new_static("Running"),
            Self::Exited(code) => format!("Exited ({code})").into(),
            Self::Failed(_) => SharedString::new_static("Error"),
        }
    }
}

pub(super) enum TerminalSessionEvent {
    OpenFile(PathBuf, Option<u32>, Option<u32>, AnyWindowHandle),
    AttentionChanged,
    MetadataChanged(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardNotice {
    Copied,
    CopiedByProgram,
    NothingSelected,
    SelectWithShift,
    NothingToPaste,
}

impl ClipboardNotice {
    fn info(self) -> (&'static str, Duration) {
        let (s, l) = (Duration::from_millis(1200), Duration::from_millis(3000));
        match self {
            Self::Copied => ("Copied", s),
            Self::CopiedByProgram => ("Copied by the program", s),
            Self::NothingSelected => ("Nothing selected", l),
            Self::SelectWithShift => ("Nothing selected · Hold Shift and drag to select text", l),
            Self::NothingToPaste => ("No text to paste", l),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HoveredLink(
    pub(super) usize,
    pub(super) Range<usize>,
    pub(super) ResolvedLink,
);

#[derive(Default)]
struct SessionRuntime {
    canonical_workspace: Option<PathBuf>,
    shell: String,
    custom_title: Option<String>,
    worker: Option<TerminalWorker>,
    is_focused: bool,
    needs_attention: bool,
    geometry: Option<TerminalGeometry>,
    render_cache: TerminalRenderCache,
    selecting: bool,
    last_select_pos: Option<(usize, usize, bool)>,
    pressed_button: Option<EngineMouseButton>,
    last_mouse_cell: Option<(usize, usize)>,
    last_hover_cell: Option<(usize, usize)>,
    last_pointer: Option<Point<Pixels>>,
    scroll_remainder_px: f32,
    ctrl_held: bool,
    hovered_link: Option<HoveredLink>,
    link_probe_gen: u64,
    link_probe_task: Option<Task<()>>,
    ime_text: String,
    ime_sel: Range<usize>,
    cursor_blinking: bool,
    clipboard_notice: Option<ClipboardNotice>,
    focus_subs: Option<(Subscription, Subscription)>,
    event_task: Option<Task<()>>,
    sync_task: Option<Task<()>>,
    cursor_task: Option<Task<()>>,
    notice_task: Option<Task<()>>,
}

struct TerminalSession {
    workspace: PathBuf,
    engine: TerminalEngine,
    size: TerminalSize,
    status: TerminalStatus,
    generation: u64,
    focus_handle: FocusHandle,
    cursor_visible: bool,
    last_input_at: Instant,
    rt: SessionRuntime,
}

impl EventEmitter<TerminalSessionEvent> for TerminalSession {}

impl TerminalSession {
    fn new(workspace: PathBuf, size: TerminalSize, cx: &mut Context<Self>) -> Self {
        Self {
            workspace,
            engine: new_engine(size),
            size,
            status: TerminalStatus::Dormant,
            generation: 1,
            focus_handle: cx.focus_handle().tab_stop(true),
            cursor_visible: true,
            last_input_at: Instant::now(),
            rt: SessionRuntime::default(),
        }
    }

    fn clear_attention(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.rt.needs_attention {
            return false;
        }
        self.rt.needs_attention = false;
        cx.emit(TerminalSessionEvent::AttentionChanged);
        true
    }

    fn resize(&mut self, size: TerminalSize, cx: &mut Context<Self>) {
        if self.size == size {
            return;
        }
        self.size = size;
        self.engine.resize(size.rows, size.cols);
        if let Some(worker) = &self.rt.worker {
            let _ = worker.resize(size);
        }
        cx.notify();
    }

    fn send_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() || !matches!(self.status, TerminalStatus::Running) {
            return;
        }
        self.clear_attention(cx);
        self.engine.scroll_to_bottom();
        self.engine.clear_selection();
        self.start_cursor_blink(cx);
        self.write_pty(bytes, cx);
        cx.notify();
    }

    fn write_pty(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() || !matches!(self.status, TerminalStatus::Running) {
            return;
        }
        let dead = self.rt.worker.as_ref().is_none_or(|w| {
            matches!(
                w.try_write_bytes(bytes),
                Err(std::sync::mpsc::TrySendError::Disconnected(()))
            )
        });
        if dead {
            self.status = TerminalStatus::Failed(
                "The terminal is no longer accepting input. Restart it to continue.".into(),
            );
            cx.emit(TerminalSessionEvent::MetadataChanged(true));
            cx.notify();
        }
    }

    fn pump_events(
        events: async_channel::Receiver<TerminalEvent>,
        gen_id: u64,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |view, cx| {
            let mut last_flush = Instant::now() - OUTPUT_BATCH_INTERVAL;
            let mut batch = Vec::with_capacity(8);
            while let Ok(first) = events.recv().await {
                if let Some(wait) = OUTPUT_BATCH_INTERVAL.checked_sub(last_flush.elapsed()) {
                    cx.background_executor().timer(wait).await;
                }
                batch.clear();
                batch.push(first);
                while batch.len() < 64
                    && let Ok(ev) = events.try_recv()
                {
                    batch.push(ev);
                }
                last_flush = Instant::now();
                let keep = view
                    .update(cx, |v, cx| {
                        let same = v.generation == gen_id;
                        if same {
                            v.apply_events(&mut batch, cx);
                        }
                        same
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
    }

    fn apply_events(&mut self, events: &mut Vec<TerminalEvent>, cx: &mut Context<Self>) {
        let prev_title_gen = self.engine.title_generation();
        let (mut status_changed, mut shell_changed, mut had_output) = (false, false, false);
        for event in events.drain(..) {
            match event {
                TerminalEvent::Started { shell } => {
                    shell_changed |= self.rt.shell != shell;
                    self.rt.shell = shell;
                    status_changed |= self.status != TerminalStatus::Running;
                    self.status = TerminalStatus::Running;
                }
                TerminalEvent::Output(bytes) => {
                    had_output = true;
                    let replies = self.engine.feed(&bytes);
                    if let Some(worker) = &self.rt.worker {
                        worker.recycle_buffer(bytes);
                    }
                    self.write_pty(replies, cx);
                    if self.engine.take_bell() && !self.rt.is_focused && !self.rt.needs_attention {
                        self.rt.needs_attention = true;
                        cx.emit(TerminalSessionEvent::AttentionChanged);
                    }
                }
                TerminalEvent::Exited { code } => {
                    let next = TerminalStatus::Exited(code);
                    status_changed |= self.status != next;
                    self.status = next;
                    self.rt.worker = None;
                }
                TerminalEvent::Error { summary }
                    if !matches!(self.status, TerminalStatus::Exited(_)) =>
                {
                    let next = TerminalStatus::Failed(summary);
                    status_changed |= self.status != next;
                    self.status = next;
                }
                TerminalEvent::Error { .. } => {}
            }
        }
        if had_output {
            self.clear_hovered_link();
        }
        self.publish_program_copy(cx);
        self.schedule_sync_timeout(cx);
        if status_changed || shell_changed || self.engine.title_generation() != prev_title_gen {
            cx.emit(TerminalSessionEvent::MetadataChanged(status_changed));
        }
        if status_changed || self.engine.sync_deadline().is_none() {
            cx.notify();
        }
    }

    fn publish_program_copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.engine.take_clipboard() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.show_clipboard_notice(ClipboardNotice::CopiedByProgram, cx);
        }
    }

    fn show_clipboard_notice(&mut self, notice: ClipboardNotice, cx: &mut Context<Self>) {
        self.rt.clipboard_notice = Some(notice);
        self.rt.notice_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(notice.info().1).await;
            let _ = view.update(cx, |v, cx| {
                v.rt.clipboard_notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn schedule_sync_timeout(&mut self, cx: &mut Context<Self>) {
        self.rt.sync_task = None;
        let Some(deadline) = self.engine.sync_deadline() else {
            return;
        };
        let gen_id = self.generation;
        self.rt.sync_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(Instant::now()))
                .await;
            let _ = view.update(cx, |v, cx| {
                if v.generation != gen_id {
                    return;
                }
                let replies = v.engine.flush_sync_timeout(Instant::now());
                v.write_pty(replies, cx);
                v.publish_program_copy(cx);
                v.schedule_sync_timeout(cx);
                cx.notify();
            });
        }));
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1).max(1);
        let shell = TerminalShell::global(cx).program.clone();
        let worker = TerminalWorker::spawn_with_shell(self.workspace.clone(), self.size, shell);
        self.rt.event_task = Some(Self::pump_events(worker.events(), self.generation, cx));
        self.rt.worker = Some(worker);
        self.engine = new_engine(self.size);
        self.rt.render_cache.invalidate();
        self.clear_attention(cx);
        self.clear_hovered_link();
        self.rt.ime_text.clear();
        self.rt.ime_sel = 0..0;
        self.rt.selecting = false;
        self.rt.last_select_pos = None;
        self.rt.pressed_button = None;
        self.rt.clipboard_notice = None;
        self.rt.sync_task = None;
        self.rt.notice_task = None;
        self.status = TerminalStatus::Starting;
        cx.emit(TerminalSessionEvent::MetadataChanged(true));
        cx.notify();
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.engine.selected_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.engine.clear_selection();
        self.show_clipboard_notice(ClipboardNotice::Copied, cx);
        true
    }
}

fn new_engine(size: TerminalSize) -> TerminalEngine {
    let mut engine = TerminalEngine::new(size.rows, size.cols);
    apply_engine_appearance(&mut engine);
    engine
}

fn apply_engine_appearance(engine: &mut TerminalEngine) {
    let rgb = |c: Rgba| {
        let c = u32::from(c);
        ((c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8)
    };
    engine.set_default_colors(rgb(theme::bone_dim()), rgb(theme::canvas()));
}

enum FileTab {
    Editor(Entity<FileEditor>),
    Image(Entity<ImageViewer>),
}

macro_rules! dispatch_file_tab {
    ($self:expr, $e:ident => $body:expr) => {
        match $self {
            FileTab::Editor($e) => $body,
            FileTab::Image($e) => $body,
        }
    };
}

impl FileTab {
    fn editor(&self) -> Option<&Entity<FileEditor>> {
        match self {
            Self::Editor(e) => Some(e),
            Self::Image(_) => None,
        }
    }

    fn is_blocked(&self, allow_dirty: bool, cx: &gpui::App) -> bool {
        let busy = dispatch_file_tab!(self, v => v.read(cx).is_busy());
        busy || (!allow_dirty && self.editor().is_some_and(|e| e.read(cx).is_dirty()))
    }
}

enum TabContent {
    Terminal(Entity<TerminalSession>),
    Agy(Entity<AgyPane>),
    Codex(Entity<CodexPane>),
    File {
        path: PathBuf,
        path_display: SharedString,
        tab: FileTab,
    },
    Diff {
        title: SharedString,
        view: Entity<DiffView>,
    },
}

impl TabContent {
    fn terminal(&self) -> Option<&Entity<TerminalSession>> {
        match self {
            Self::Terminal(s) => Some(s),
            _ => None,
        }
    }

    fn agy(&self) -> Option<&Entity<AgyPane>> {
        match self {
            Self::Agy(p) => Some(p),
            _ => None,
        }
    }

    fn editor(&self) -> Option<&Entity<FileEditor>> {
        match self {
            Self::File { tab, .. } => tab.editor(),
            _ => None,
        }
    }

    fn view(&self) -> gpui::AnyView {
        match self {
            Self::Terminal(s) => s.clone().into(),
            Self::Agy(p) => p.clone().into(),
            Self::Codex(p) => p.clone().into(),
            Self::File { tab, .. } => dispatch_file_tab!(tab, v => v.clone().into()),
            Self::Diff { view, .. } => view.clone().into(),
        }
    }
}

struct WorkspaceTab {
    id: u64,
    content: TabContent,
    _sub: Subscription,
}

struct TabRename(u64, Entity<InputState>, #[allow(dead_code)] Subscription);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DropdownKind {
    TabList = 0,
    LayoutMenu = 1,
    NewTabMenu = 2,
}

pub(super) struct DropdownState {
    pub(super) open: bool,
    pub(super) focus: FocusHandle,
    pub(super) bounds: Option<Bounds<Pixels>>,
}

pub(crate) struct TerminalView {
    workspace: PathBuf,
    git_branch: Option<SharedString>,
    tabs: Vec<WorkspaceTab>,
    active: usize,
    last_terminal_id: Option<u64>,
    next_id: u64,
    agent_bridge: agent_bridge::AgentCoordinator,
    inspected_worker: Option<u64>,
    worker_chats: std::collections::HashMap<u64, team::ChatKey>,
    collapsed_teams: std::collections::HashSet<u64>,
    fallback_focus: FocusHandle,
    close_pending: bool,
    files_locked: bool,
    rename: Option<TabRename>,
    dropdowns: [DropdownState; 3],
    layout_menu_selected: usize,
    new_tab_menu_selected: usize,
    grid: TerminalGrid,
    cells: Vec<Option<u64>>,
    grid_resized: bool,
    pane_focus: Vec<FocusHandle>,
    snap: Option<snap::SnapDrag>,
}

impl TerminalView {
    fn next_tab_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn terminals(&self) -> impl Iterator<Item = (u64, &Entity<TerminalSession>)> {
        self.tabs
            .iter()
            .filter_map(|t| t.content.terminal().map(|s| (t.id, s)))
    }

    fn editors(&self) -> impl Iterator<Item = (u64, &Entity<FileEditor>)> {
        self.tabs
            .iter()
            .filter_map(|t| t.content.editor().map(|e| (t.id, e)))
    }

    fn is_protected_editor(tab: &WorkspaceTab, cx: &gpui::App) -> bool {
        tab.content.editor().is_some_and(|e| {
            let e = e.read(cx);
            e.is_dirty() || e.is_saving()
        })
    }

    fn subscribe_session(
        session: &Entity<TerminalSession>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(session, |_, _, ev: &TerminalSessionEvent, cx| match ev {
            TerminalSessionEvent::OpenFile(path, line, col, win) => {
                let (path, line, col, win) = (path.clone(), *line, *col, *win);
                let weak = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = win.update(cx, |_, w, cx| {
                        let _ = weak.update(cx, |v, cx| v.open_file_at(path, line, col, w, cx));
                    });
                });
            }
            TerminalSessionEvent::AttentionChanged => {
                cx.emit(TerminalPanelEvent::ContentChanged);
                cx.notify();
            }
            TerminalSessionEvent::MetadataChanged(changed) => {
                if *changed {
                    cx.emit(TerminalPanelEvent::ContentChanged);
                }
                cx.notify();
            }
        })
    }

    pub(crate) fn new(workspace: PathBuf, cx: &mut Context<Self>) -> Self {
        let session =
            cx.new(|cx| TerminalSession::new(workspace.clone(), TerminalSize::default(), cx));
        let sub = Self::subscribe_session(&session, cx);
        let dd = |cx: &mut Context<Self>| DropdownState {
            open: false,
            focus: cx.focus_handle(),
            bounds: None,
        };
        Self {
            workspace,
            git_branch: None,
            tabs: vec![WorkspaceTab {
                id: 1,
                content: TabContent::Terminal(session),
                _sub: sub,
            }],
            active: 0,
            last_terminal_id: Some(1),
            next_id: 2,
            agent_bridge: agent_bridge::AgentCoordinator::default(),
            inspected_worker: None,
            worker_chats: Default::default(),
            collapsed_teams: Default::default(),
            fallback_focus: cx.focus_handle(),
            close_pending: false,
            files_locked: false,
            rename: None,
            dropdowns: [dd(cx), dd(cx), dd(cx)],
            layout_menu_selected: 0,
            new_tab_menu_selected: 0,
            grid: TerminalGrid::default(),
            cells: vec![Some(1)],
            grid_resized: false,
            pane_focus: (0..terminal_grid::MAX_CELLS)
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect(),
            snap: None,
        }
    }

    pub(crate) fn set_git_branch(&mut self, branch: Option<SharedString>, cx: &mut Context<Self>) {
        if self.git_branch == branch {
            return;
        }
        self.git_branch = branch.clone();
        for tab in &self.tabs {
            match &tab.content {
                TabContent::Agy(agy) => {
                    agy.update(cx, |p, cx| p.set_git_branch(branch.clone(), cx));
                }
                TabContent::Codex(codex) => {
                    codex.update(cx, |p, cx| p.set_git_branch(branch.clone(), cx));
                }
                _ => {}
            }
        }
    }

    fn invalidate_tabs(&mut self, recolor: bool, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            match &tab.content {
                TabContent::Terminal(s) => s.update(cx, |s, cx| {
                    if recolor {
                        apply_engine_appearance(&mut s.engine);
                    }
                    s.rt.render_cache.invalidate();
                    cx.notify();
                }),
                TabContent::Agy(p) => p.update(cx, |_, cx| cx.notify()),
                TabContent::Codex(p) => p.update(cx, |_, cx| cx.notify()),
                TabContent::File { tab, .. } => {
                    dispatch_file_tab!(tab, v => v.update(cx, |_, cx| cx.notify()))
                }
                TabContent::Diff { view, .. } => view.update(cx, |_, cx| cx.notify()),
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_appearance(&mut self, cx: &mut Context<Self>) {
        self.invalidate_tabs(true, cx);
    }

    pub(crate) fn apply_terminal_font(&mut self, cx: &mut Context<Self>) {
        self.invalidate_tabs(false, cx);
    }

    pub(crate) fn restore_layout(&mut self, count: usize, active: usize, cx: &mut Context<Self>) {
        let count = count.min(MAX_TERMINAL_TABS);
        let mut retained = 0;
        self.tabs.retain(|t| {
            t.content.terminal().is_none() || {
                retained += 1;
                retained <= count
            }
        });
        while self.terminal_count() < count {
            self.push_tab(cx);
        }
        self.active = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.content.terminal().is_some())
            .nth(active.min(count.saturating_sub(1)))
            .map_or(0, |(i, _)| i);
        self.last_terminal_id = self
            .tabs
            .get(self.active)
            .filter(|t| t.content.terminal().is_some())
            .map(|t| t.id);
        self.sync_cells();
        cx.notify();
    }

    pub(crate) fn terminal_count(&self) -> usize {
        self.terminals().count()
    }

    pub(crate) fn layout_snapshot(&self) -> (usize, usize) {
        let (mut count, mut active) = (0, 0);
        for (id, _) in self.terminals() {
            if Some(id) == self.last_terminal_id {
                active = count;
            }
            count += 1;
        }
        (count, active)
    }

    pub(crate) fn tab_titles_snapshot(&self, cx: &gpui::App) -> Vec<Option<String>> {
        self.terminals()
            .map(|(_, s)| s.read(cx).rt.custom_title.clone())
            .collect()
    }

    pub(crate) fn restore_tab_titles(&mut self, titles: &[Option<String>], cx: &mut Context<Self>) {
        let sessions: Vec<_> = self.terminals().map(|(_, s)| s.clone()).collect();
        for (s, title) in sessions.into_iter().zip(titles) {
            if let Some(title) = title {
                s.update(cx, |s, _| s.rt.custom_title = Some(title.clone()));
            }
        }
        cx.notify();
    }

    pub(crate) fn focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get(self.active)
            && t.content.terminal().is_some()
        {
            self.last_terminal_id = Some(t.id);
        }
        self.activate(cx);
        if self.focus_inspected_worker(w, cx) {
            return;
        }
        match self.tabs.get(self.active).map(|t| &t.content) {
            Some(TabContent::Terminal(s)) => w.focus(&s.read(cx).focus_handle),
            Some(TabContent::Agy(p)) => p.update(cx, |p, cx| p.focus(w, cx)),
            Some(TabContent::Codex(p)) => p.update(cx, |p, cx| p.focus(w, cx)),
            Some(TabContent::File { tab, .. }) => {
                dispatch_file_tab!(tab, v => v.update(cx, |v, cx| v.focus(w, cx)))
            }
            Some(TabContent::Diff { view, .. }) => w.focus(&view.read(cx).focus),
            None => w.focus(&self.fallback_focus),
        }
    }

    pub(crate) fn has_running_sessions(&self, cx: &gpui::App) -> bool {
        self.terminals()
            .any(|(_, s)| s.read(cx).status.is_running())
            || self.tabs.iter().any(|tab| match &tab.content {
                TabContent::Agy(p) => p.read(cx).is_working(),
                TabContent::Codex(p) => p.read(cx).is_working(),
                _ => false,
            })
    }

    pub(crate) fn terminal_summary(&self, cx: &gpui::App) -> TerminalSummary {
        let mut sum = TerminalSummary::default();
        for (_, session) in self.terminals() {
            let s = session.read(cx);
            sum.count += 1;
            sum.attention += usize::from(s.rt.needs_attention);
            match s.status {
                TerminalStatus::Exited(_) => sum.exited += 1,
                TerminalStatus::Failed(_) => sum.failed += 1,
                _ => {}
            }
        }
        sum
    }

    pub(crate) fn has_dirty_files(&self, cx: &gpui::App) -> bool {
        self.editors().any(|(_, e)| e.read(cx).is_dirty())
    }

    pub(crate) fn has_saving_files(&self, cx: &gpui::App) -> bool {
        self.editors().any(|(_, e)| e.read(cx).is_saving())
    }

    pub(crate) fn paths_busy(&self, paths: &[PathBuf], deleting: bool, cx: &gpui::App) -> bool {
        self.tabs.iter().any(|t| {
            matches!(&t.content, TabContent::File { path, tab, .. }
                if paths.iter().any(|p| path.starts_with(p)) && tab.is_blocked(!deleting, cx))
        })
    }

    fn set_file_lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        self.files_locked = locked;
        for tab in &self.tabs {
            if let TabContent::Diff { view, .. } = &tab.content {
                view.update(cx, |v, cx| v.set_operation_busy(locked, cx));
            } else if let Some(ed) = tab.content.editor() {
                ed.update(cx, |e, cx| e.lock_saves(locked, cx));
            }
        }
    }

    pub(crate) fn begin_file_change(&mut self, allow_dirty: bool, cx: &mut Context<Self>) -> bool {
        let blocked = self.files_locked
            || self.tabs.iter().any(|t| {
                matches!(&t.content, TabContent::File { tab, .. } if tab.is_blocked(allow_dirty, cx))
            });
        if blocked {
            return false;
        }
        self.set_file_lock(true, cx);
        true
    }

    pub(crate) fn end_file_change(&mut self, cx: &mut Context<Self>) {
        self.set_file_lock(false, cx);
        cx.notify();
    }

    pub(crate) fn files_moved(&mut self, moves: &[(PathBuf, PathBuf)], cx: &mut Context<Self>) {
        for tab in &mut self.tabs {
            let TabContent::File {
                path,
                path_display,
                tab,
            } = &mut tab.content
            else {
                continue;
            };
            let moved = moves
                .iter()
                .find_map(|(f, t)| path.strip_prefix(f).ok().map(|r| t.join(r)));
            if let Some(next) = moved {
                *path = next;
                *path_display = path.to_string_lossy().into_owned().into();
                dispatch_file_tab!(tab, v => v.update(cx, |v, cx| v.retarget(path.clone(), cx)));
            }
        }
        cx.notify();
    }

    pub(crate) fn reload_clean_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let diffs: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|t| matches!(t.content, TabContent::Diff { .. }).then_some(t.id))
            .collect();
        for id in diffs {
            self.remove_tab(id, w, cx);
        }
        for tab in &self.tabs {
            if let TabContent::File { tab, .. } = &tab.content {
                dispatch_file_tab!(tab, v => v.update(cx, |v, cx| v.reload_clean(w, cx)));
            }
        }
    }

    pub(crate) fn save_all(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let dirty: Vec<_> = self
            .editors()
            .filter(|(_, e)| {
                let e = e.read(cx);
                e.is_dirty() && !e.is_saving()
            })
            .map(|(_, e)| e.clone())
            .collect();
        for ed in dirty {
            ed.update(cx, |e, cx| e.save(w, cx));
        }
    }

    pub(crate) fn focus_dirty_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let dirty_id = self
            .editors()
            .find(|(_, e)| e.read(cx).is_dirty())
            .map(|(id, _)| id);
        if let Some(id) = dirty_id {
            self.select_tab(id, w, cx);
        }
    }

    pub(crate) fn open_file(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        self.open_file_at(path, None, None, w, cx);
    }

    pub(crate) fn open_file_at(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        column: Option<u32>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.files_locked {
            return;
        }
        let abs = if path.is_absolute() {
            path
        } else {
            self.workspace.join(path)
        };
        let path = without_windows_verbatim_prefix(&abs);
        if let Some((id, ed)) = self.tabs.iter().find_map(|t| match &t.content {
            TabContent::File { path: p, tab, .. } if same_path(p, &path) => {
                Some((t.id, tab.editor().cloned()))
            }
            _ => None,
        }) {
            self.select_tab(id, w, cx);
            if let (Some(line), Some(ed)) = (line, ed) {
                ed.update(cx, |e, cx| e.reveal_position(line, column, w, cx));
            }
            return;
        }
        let project = self.workspace.clone();
        let tab = if crate::services::project_files::is_image_path(&path) {
            FileTab::Image(cx.new(|cx| ImageViewer::open(project, path.clone(), w, cx)))
        } else {
            let ed = cx.new(|cx| FileEditor::open(project, path.clone(), w, cx));
            if let Some(line) = line {
                ed.update(cx, |e, cx| e.reveal_position(line, column, w, cx));
            }
            FileTab::Editor(ed)
        };
        let id = self.next_tab_id();
        let sub = match &tab {
            FileTab::Editor(ed) => cx.subscribe_in(ed, w, move |v, _, ev, w, cx| match ev {
                FileEditorEvent::CloseReady => v.remove_tab(id, w, cx),
                ev => {
                    if matches!(ev, FileEditorEvent::Saved) {
                        cx.emit(TerminalPanelEvent::FilesSaved);
                    }
                    cx.emit(TerminalPanelEvent::ContentChanged);
                    cx.notify();
                }
            }),
            FileTab::Image(img) => {
                cx.subscribe_in(img, w, |_, _, ImageViewerEvent::Changed, _, cx| {
                    cx.emit(TerminalPanelEvent::ContentChanged);
                    cx.notify();
                })
            }
        };
        let path_display: SharedString = path.to_string_lossy().into_owned().into();
        let content = TabContent::File {
            path,
            path_display,
            tab,
        };
        self.tabs.push(WorkspaceTab {
            id,
            content,
            _sub: sub,
        });
        self.select_tab(id, w, cx);
    }

    pub(crate) fn open_diff(
        &mut self,
        file: ReviewFile,
        content: DiffContent,
        activate: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title: SharedString = file
            .commit
            .as_ref()
            .map_or_else(
                || {
                    file.path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                },
                |c| c.summary.subject.clone(),
            )
            .into();
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| matches!(t.content, TabContent::Diff { .. }))
        {
            if let TabContent::Diff { title: label, view } = &mut tab.content {
                *label = title;
                view.update(cx, |v, cx| {
                    v.update_snapshot(file, content, cx);
                    v.set_operation_busy(self.files_locked, cx);
                });
            }
            let id = tab.id;
            if !activate || !self.select_tab(id, w, cx) {
                cx.notify();
            }
            return;
        }
        if !activate {
            return;
        }
        let view = cx.new(|cx| DiffView::new(self.workspace.clone(), file, content, w, cx));
        view.update(cx, |v, cx| v.set_operation_busy(self.files_locked, cx));
        let sub = cx.subscribe_in(&view, w, |pane, diff, ev: &diff::DiffEvent, w, cx| {
            let file = diff.read(cx).file.clone();
            match ev {
                diff::DiffEvent::OpenFile => pane.open_file(file.path, w, cx),
                diff::DiffEvent::Review(action) => {
                    cx.emit(TerminalPanelEvent::Review {
                        file,
                        action: action.clone(),
                    });
                }
            }
        });
        let id = self.next_tab_id();
        self.tabs.push(WorkspaceTab {
            id,
            content: TabContent::Diff { title, view },
            _sub: sub,
        });
        self.select_tab(id, w, cx);
    }

    pub(crate) fn close_active_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.dismiss_worker(w, cx) {
            return;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            self.close_tab(tab.id, w, cx);
        }
    }

    pub(crate) fn cycle_tab(&mut self, reverse: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        if !self.grid.is_single()
            && let Some(next) = terminal_grid::cycle(&self.cells, self.focused_cell(), reverse)
            && let Some(id) = self.cells[next]
        {
            self.select_tab(id, w, cx);
            return;
        }
        let len = self.tabs.len();
        for step in 1..=len {
            let idx = (self.active + if reverse { len - step } else { step }) % len;
            if self.worker_owner(self.tabs[idx].id).is_none() {
                self.select_tab(self.tabs[idx].id, w, cx);
                break;
            }
        }
    }

    pub(crate) fn activate(&mut self, cx: &mut Context<Self>) {
        let sessions: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i == self.active || self.is_shown(t.id))
            .filter_map(|(_, t)| t.content.terminal().cloned())
            .collect();
        for s in sessions {
            s.update(cx, |s, cx| {
                if matches!(s.status, TerminalStatus::Dormant) {
                    s.restart(cx);
                }
            });
        }
    }

    fn spawn_terminal(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        if self.terminal_count() >= MAX_TERMINAL_TABS {
            return None;
        }
        let id = self.next_tab_id();
        let size = self
            .terminals()
            .next()
            .map_or_else(TerminalSize::default, |(_, s)| s.read(cx).size);
        let ws = self.workspace.clone();
        let session = cx.new(|cx| TerminalSession::new(ws, size, cx));
        let sub = Self::subscribe_session(&session, cx);
        self.tabs.push(WorkspaceTab {
            id,
            content: TabContent::Terminal(session),
            _sub: sub,
        });
        Some(id)
    }

    fn push_tab(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.spawn_terminal(cx) else {
            return false;
        };
        self.show_tab(id);
        self.active = self.tabs.len() - 1;
        self.last_terminal_id = Some(id);
        true
    }

    pub(crate) fn add_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.push_tab(cx) {
            self.focus(w, cx);
            cx.emit(TerminalPanelEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub(crate) fn add_agy_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let id = self.spawn_agy_tab(w, cx);
        self.select_tab(id, w, cx);
    }

    fn spawn_agy_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) -> u64 {
        let id = self.next_tab_id();
        let bridge_server = self.register_agent_bridge(
            id,
            crate::services::agent_bridge::AgentProvider::Agy,
            w,
            cx,
        );
        let ws = self.workspace.clone();
        let branch = self.git_branch.clone();
        let pane = cx.new(|cx| AgyPane::new(ws, branch, bridge_server, false, w, cx));
        self.attach_agy_tab(Some(id), pane, w, cx)
    }

    fn attach_agy_tab(
        &mut self,
        reserved_id: Option<u64>,
        pane: Entity<AgyPane>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = reserved_id.unwrap_or_else(|| self.next_tab_id());
        let sub = cx.subscribe_in(&pane, w, move |v, _, ev: &AgyPaneEvent, w, cx| match ev {
            AgyPaneEvent::OpenFile(path) => {
                v.dismiss_worker(w, cx);
                v.open_file(path.clone(), w, cx)
            }
            AgyPaneEvent::MetadataChanged => {
                v.poll_agent_bridge(w, cx);
                cx.emit(TerminalPanelEvent::ContentChanged);
                cx.notify();
            }
        });
        self.tabs.push(WorkspaceTab {
            id,
            content: TabContent::Agy(pane),
            _sub: sub,
        });
        id
    }

    fn add_codex_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let id = self.spawn_codex_tab(w, cx);
        self.select_tab(id, w, cx);
    }

    fn spawn_codex_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) -> u64 {
        let id = self.next_tab_id();
        let bridge_server = self.register_agent_bridge(
            id,
            crate::services::agent_bridge::AgentProvider::Codex,
            w,
            cx,
        );
        let workspace = self.workspace.clone();
        let branch = self.git_branch.clone();
        let pane = cx.new(|cx| CodexPane::new(workspace, branch, bridge_server, None, w, cx));
        self.attach_codex_tab(Some(id), pane, w, cx)
    }

    fn attach_codex_tab(
        &mut self,
        reserved_id: Option<u64>,
        pane: Entity<CodexPane>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = reserved_id.unwrap_or_else(|| self.next_tab_id());
        let sub = cx.subscribe_in(&pane, w, move |v, _, ev: &CodexPaneEvent, w, cx| match ev {
            CodexPaneEvent::OpenFile(path) => {
                v.dismiss_worker(w, cx);
                v.open_file(path.clone(), w, cx)
            }
            CodexPaneEvent::MetadataChanged => {
                v.poll_agent_bridge(w, cx);
                cx.emit(TerminalPanelEvent::ContentChanged);
                cx.notify();
            }
        });
        self.tabs.push(WorkspaceTab {
            id,
            content: TabContent::Codex(pane),
            _sub: sub,
        });
        id
    }

    fn select_tab(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(owner) = self.worker_owner(id) {
            self.inspect_worker(owner, id, w, cx);
            return true;
        }
        self.inspected_worker = None;
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        let (was_active, prev_term, prev_shown) =
            (self.active == idx, self.last_terminal_id, self.is_shown(id));
        self.show_tab(id);
        self.active = idx;
        if self.tabs[idx].content.terminal().is_some() {
            self.last_terminal_id = Some(id);
        }
        self.focus(w, cx);
        if was_active && prev_shown {
            return false;
        }
        cx.emit(if self.last_terminal_id != prev_term || !prev_shown {
            TerminalPanelEvent::LayoutChanged
        } else {
            TerminalPanelEvent::ContentChanged
        });
        cx.notify();
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm_if(
        &mut self,
        ask: bool,
        title: &str,
        detail: &str,
        confirm_label: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !ask {
            action(self, w, cx);
            return;
        }
        self.close_pending = true;
        let answer = w.prompt(
            gpui::PromptLevel::Warning,
            title,
            Some(detail),
            &["Cancel", confirm_label],
            cx,
        );
        let handle = w.window_handle();
        cx.spawn(async move |view, cx| {
            let ok = answer.await.ok() == Some(1);
            let _ = handle.update(cx, |_, w, cx| {
                let _ = view.update(cx, |v, cx| {
                    v.close_pending = false;
                    if ok {
                        action(v, w, cx);
                    } else {
                        v.focus(w, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn close_tab(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = (!self.close_pending)
            .then(|| self.tabs.iter().find(|t| t.id == id))
            .flatten()
        else {
            return;
        };
        if let Some(ed) = tab.content.editor().cloned() {
            ed.update(cx, |e, cx| e.request_close(w, cx));
            return;
        }
        if self.has_team(id) {
            self.confirm_if(
                true,
                "Close this conversation?",
                "This will also close its delegated agents and stop any running work.",
                "Close team",
                w,
                cx,
                move |v, w, cx| v.remove_tab(id, w, cx),
            );
            return;
        }
        if let Some(agy) = tab.content.agy() {
            let working = agy.read(cx).is_working();
            self.confirm_if(
                working,
                "Close this Antigravity tab?",
                "Antigravity is still running a task in this tab and will stop.",
                "Close tab",
                w,
                cx,
                move |v, w, cx| v.remove_tab(id, w, cx),
            );
            return;
        }
        if let TabContent::Codex(pane) = &tab.content {
            let working = pane.read(cx).is_working();
            self.confirm_if(
                working,
                "Close this Codex tab?",
                "The active Codex turn will stop.",
                "Close tab",
                w,
                cx,
                move |v, w, cx| v.remove_tab(id, w, cx),
            );
            return;
        }
        let running = tab
            .content
            .terminal()
            .is_some_and(|s| s.read(cx).status.is_running());
        self.confirm_if(
            running,
            "Close this terminal?",
            "The shell and any commands running in this terminal will stop.",
            "Close terminal",
            w,
            cx,
            move |v, w, cx| v.remove_tab(id, w, cx),
        );
    }

    fn finish_tab_change(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            self.dropdowns[DropdownKind::TabList as usize].open = false;
        }
        self.sync_cells();
        self.focus(w, cx);
        cx.emit(TerminalPanelEvent::LayoutChanged);
        cx.notify();
    }

    fn remove_tab(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_team(id) {
            let children: Vec<_> = self
                .tabs
                .iter()
                .filter(|t| self.worker_owner(t.id) == Some(id))
                .map(|t| t.id)
                .collect();
            for child in children {
                self.remove_tab(child, w, cx);
            }
        }
        self.collapsed_teams.remove(&id);
        self.worker_chats.remove(&id);
        if self.inspected_worker == Some(id) {
            self.inspected_worker = None;
        }
        if self.rename.as_ref().is_some_and(|r| r.0 == id) {
            self.rename = None;
        }
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let vacated = self.cells.iter().position(|c| *c == Some(id));
        self.tabs.remove(idx);
        self.on_agent_tab_closed(id, w, cx);
        if self.last_terminal_id == Some(id) {
            let next = self.terminals().next().map(|(id, _)| id);
            self.last_terminal_id = next;
        }
        if self.tabs.is_empty() {
            self.dropdowns[DropdownKind::TabList as usize].open = false;
            self.active = 0;
            self.cells.fill(None);
            cx.emit(TerminalPanelEvent::CloseRequested);
            cx.notify();
            return;
        }
        self.active = selection_after_removal(self.active, idx, self.tabs.len());
        if let Some(parent) = self.worker_owner(self.tabs[self.active].id)
            && let Some(index) = self.tabs.iter().position(|t| t.id == parent)
        {
            self.active = index;
        }
        if let Some(slot) = vacated {
            self.cells[slot] = None;
        }
        let active_id = self.tabs[self.active].id;
        if !self.is_shown(active_id) {
            let slot = vacated
                .or_else(|| self.cells.iter().position(Option::is_none))
                .unwrap_or(0);
            self.cells[slot] = Some(active_id);
        }
        self.finish_tab_change(w, cx);
    }

    fn begin_rename_tab(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self
            .terminals()
            .enumerate()
            .find(|(_, (t, _))| *t == id)
            .map(|(i, (_, s))| {
                let s = s.read(cx);
                s.rt.custom_title
                    .clone()
                    .unwrap_or_else(|| tab_label(s.engine.title(), &s.rt.shell, i + 1))
            })
        else {
            return;
        };
        let input = cx.new(|cx| {
            let mut inp = InputState::new(w, cx).placeholder("Tab name");
            inp.set_value(current, w, cx);
            inp.focus(w, cx);
            inp
        });
        let sub = cx.subscribe_in(&input, w, |v, _, ev: &InputEvent, w, cx| match ev {
            InputEvent::PressEnter { .. } => v.finish_rename(true, w, cx),
            InputEvent::Blur => v.finish_rename(false, w, cx),
            _ => {}
        });
        self.rename = Some(TabRename(id, input, sub));
        cx.notify();
    }

    fn finish_rename(&mut self, commit: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(TabRename(id, input, _)) = self.rename.take() else {
            return;
        };
        if commit && let Some((_, s)) = self.terminals().find(|(tid, _)| *tid == id) {
            let next = sanitize_tab_title(&input.read(cx).value());
            s.update(cx, |s, _| s.rt.custom_title = next);
            cx.emit(TerminalPanelEvent::LayoutChanged);
        }
        self.focus(w, cx);
        cx.notify();
    }

    fn request_restart_tab(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = (!self.close_pending)
            .then(|| {
                self.terminals()
                    .find(|(t, _)| *t == id)
                    .map(|(_, s)| s.clone())
            })
            .flatten()
        else {
            return;
        };
        let running = session.read(cx).status.is_running();
        self.confirm_if(
            running,
            "Restart this terminal?",
            "The shell and any commands running in this terminal will stop.",
            "Restart terminal",
            w,
            cx,
            move |v, w, cx| {
                session.update(cx, |s, cx| s.restart(cx));
                v.select_tab(id, w, cx);
            },
        );
    }

    fn close_other_tabs(&mut self, keep_id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.close_pending || self.tabs.len() <= 1 || !self.tabs.iter().any(|t| t.id == keep_id)
        {
            return;
        }
        if let Some(dirty_id) = self
            .tabs
            .iter()
            .find(|t| t.id != keep_id && Self::is_protected_editor(t, cx))
            .map(|t| t.id)
        {
            self.select_tab(dirty_id, w, cx);
            self.close_tab(dirty_id, w, cx);
            return;
        }
        let running = self.tabs.iter().any(|tab| {
            tab.id != keep_id
                && self.worker_owner(tab.id) != Some(keep_id)
                && match &tab.content {
                    TabContent::Terminal(session) => session.read(cx).status.is_running(),
                    TabContent::Agy(pane) => pane.read(cx).is_working(),
                    TabContent::Codex(pane) => pane.read(cx).is_working(),
                    _ => false,
                }
        });
        let n = self.tab_ids().len().saturating_sub(1);
        let title = format!("Close {n} other tab{}?", if n == 1 { "" } else { "s" });
        self.confirm_if(
            running,
            &title,
            "Running shells and agent turns in those tabs will stop.",
            "Close other tabs",
            w,
            cx,
            move |v, w, cx| v.remove_other_tabs(keep_id, w, cx),
        );
    }

    fn remove_other_tabs(&mut self, keep_id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.rename.as_ref().is_some_and(|r| r.0 != keep_id) {
            self.rename = None;
        }
        let keep_workers: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| self.worker_owner(t.id) == Some(keep_id))
            .map(|t| t.id)
            .collect();
        self.tabs.retain(|t| {
            t.id == keep_id || keep_workers.contains(&t.id) || Self::is_protected_editor(t, cx)
        });
        self.collapsed_teams.retain(|id| *id == keep_id);
        self.worker_chats.retain(|id, _| keep_workers.contains(id));
        self.inspected_worker = None;
        self.on_other_tabs_closed(keep_id, w, cx);
        self.active = self.tabs.iter().position(|t| t.id == keep_id).unwrap_or(0);
        let next = self
            .terminals()
            .find(|(id, _)| *id == keep_id)
            .or_else(|| self.terminals().next())
            .map(|(id, _)| id);
        self.last_terminal_id = next;
        self.finish_tab_change(w, cx);
    }

    pub(super) fn set_dropdown_open(
        &mut self,
        kind: DropdownKind,
        open: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let idx = kind as usize;
        self.dropdowns[idx].open = open;
        if open {
            if kind == DropdownKind::LayoutMenu {
                self.layout_menu_selected = SHAPES
                    .iter()
                    .position(|s| *s == self.grid.shape())
                    .unwrap_or(0);
            } else if kind == DropdownKind::NewTabMenu {
                self.new_tab_menu_selected = if self.terminal_count() < MAX_TERMINAL_TABS {
                    0
                } else {
                    1
                };
            }
            for (i, dd) in self.dropdowns.iter_mut().enumerate() {
                if i != idx {
                    dd.open = false;
                }
            }
            w.focus(&self.dropdowns[idx].focus);
        } else if self.dropdowns[idx].focus.is_focused(w) {
            self.focus(w, cx);
        }
        cx.notify();
    }

    pub(super) fn dropdown_host(
        &self,
        kind: DropdownKind,
        trigger: impl IntoElement,
        menu: impl FnOnce(&Self, &mut Context<Self>) -> AnyElement,
        cx: &mut Context<Self>,
    ) -> Div {
        let idx = kind as usize;
        div()
            .relative()
            .flex_shrink_0()
            .on_children_prepainted(cx.processor(move |v, b: Vec<Bounds<Pixels>>, _, _| {
                v.dropdowns[idx].bounds = b.first().copied();
            }))
            .child(trigger)
            .when(self.dropdowns[idx].open, |w| {
                let popup = anchored()
                    .anchor(Corner::TopRight)
                    .snap_to_window()
                    .child(menu(self, cx));
                let pos = div()
                    .absolute()
                    .top(px(chrome::TAB_LIST_BUTTON + chrome::MENU_GAP));
                w.child(pos.right_0().child(deferred(popup).with_priority(1)))
            })
    }

    pub(super) fn dropdown_menu(
        &self,
        id: &'static str,
        kind: DropdownKind,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let idx = kind as usize;
        let el = popup_shell(width)
            .id(id)
            .track_focus(&self.dropdowns[idx].focus);
        let el = el.tab_group().occlude().font_family(chrome::CHROME_FONT);
        let el = el
            .text_size(px(chrome::CONTROL_TEXT_SIZE))
            .line_height(px(chrome::CONTROL_LINE_HEIGHT));
        el.text_color(theme::bone())
            .border_color(theme::edge_hard())
            .on_mouse_down_out(cx.listener(move |v, e: &gpui::MouseDownEvent, w, cx| {
                if !v.dropdowns[idx]
                    .bounds
                    .is_some_and(|b| b.contains(&e.position))
                {
                    v.set_dropdown_open(kind, false, w, cx);
                }
            }))
    }
}

pub(super) fn flex_fill() -> Div {
    div().flex_1().min_w_0().min_h_0()
}

pub(super) fn fill_layer() -> Div {
    div().absolute().top_0().left_0().size_full()
}

pub(super) fn trunc(child: impl IntoElement) -> Div {
    div().flex_1().min_w_0().truncate().child(child)
}

pub(super) fn chrome_pill() -> Div {
    let el = div()
        .flex()
        .items_center()
        .border_1()
        .border_color(theme::edge_hard());
    let el = el
        .rounded(px(chrome::CONTROL_RADIUS))
        .bg(theme::panel_lift());
    el.font_family(chrome::CHROME_FONT)
        .text_color(theme::bone())
}

pub(super) fn status_badge(text: SharedString, color: Rgba) -> Div {
    let el = div().flex_shrink_0().font_family(theme::mono());
    el.text_size(px(chrome::DETAIL_TEXT_SIZE))
        .text_color(color)
        .child(text)
}

pub(super) fn tab_surface(id: impl Into<ElementId>, active: bool, shown: bool) -> Stateful<Div> {
    let border = if active {
        theme::focus()
    } else if shown {
        theme::edge_hard()
    } else {
        gpui::rgba(0)
    };
    let fg = if active || shown {
        theme::bone()
    } else {
        theme::ash()
    };
    let el = div()
        .id(id)
        .flex_shrink_0()
        .flex()
        .items_center()
        .border_b_2()
        .tab_index(0);
    el.border_color(border)
        .text_color(fg)
        .focus_visible(|e| e.text_color(theme::focus()))
}

pub(super) fn popup_trigger(id: impl Into<ElementId>, open: bool) -> Stateful<Div> {
    let bg = if open {
        theme::selection()
    } else {
        gpui::rgba(0)
    };
    let el = div()
        .id(id)
        .size(px(chrome::TAB_LIST_BUTTON))
        .flex()
        .items_center()
        .justify_center();
    let el = el
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(gpui::rgba(0))
        .bg(bg);
    el.tab_index(0)
        .cursor_pointer()
        .hover(|b| b.bg(theme::panel_hover()))
        .focus_visible(|b| b.border_color(theme::focus()))
}

pub(super) fn option_row(id: impl Into<ElementId>, selected: bool) -> Stateful<Div> {
    let el = div()
        .id(id)
        .h(px(chrome::OPTION_ROW_HEIGHT))
        .flex()
        .items_center();
    let el = el
        .gap(px(chrome::COMPACT_GAP))
        .rounded(px(chrome::CONTROL_RADIUS));
    el.border_1()
        .border_color(gpui::rgba(0))
        .when(selected, |r| r.bg(theme::selection()))
        .cursor_pointer()
        .when(!selected, |r| r.hover(|r| r.bg(theme::panel_hover())))
}

pub(super) fn close_btn(
    id: impl Into<ElementId>,
    size: f32,
    hover_group: Option<&'static str>,
    visible: bool,
) -> Stateful<Div> {
    let el = div()
        .id(id)
        .size(px(size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    el.rounded(px(chrome::CONTROL_RADIUS))
        .when(!visible, |b| b.invisible())
        .when_some(hover_group, |b, g| b.group_hover(g, |b| b.visible()))
        .cursor_pointer()
        .hover(|b| b.bg(theme::panel_hover()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

pub(super) fn close_x(group: &'static str, color: Rgba, hover: Rgba) -> Svg {
    icon_svg("icons/close.svg", 12.0, color).group_hover(group, move |s| s.text_color(hover))
}

const CSI_KEYS: &[(&str, u8, u8)] = &[
    ("up", 0, b'A'),
    ("down", 0, b'B'),
    ("right", 0, b'C'),
    ("left", 0, b'D'),
    ("home", b'[', b'H'),
    ("end", b'[', b'F'),
    ("f1", b'O', b'P'),
    ("f2", b'O', b'Q'),
    ("f3", b'O', b'R'),
    ("f4", b'O', b'S'),
];
const TILDE_KEYS: &[(&str, u8)] = &[
    ("insert", 2),
    ("delete", 3),
    ("pageup", 5),
    ("pagedown", 6),
    ("f5", 15),
    ("f6", 17),
    ("f7", 18),
    ("f8", 19),
    ("f9", 20),
    ("f10", 21),
    ("f11", 23),
    ("f12", 24),
];

#[cfg(test)]
fn terminal_key_bytes(keystroke: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    terminal_key_bytes_for_keymap(keystroke, app_cursor, &Keymap::default())
}

fn terminal_key_bytes_for_keymap(
    keystroke: &Keystroke,
    app_cursor: bool,
    keymap: &Keymap,
) -> Option<Vec<u8>> {
    let m = keystroke.modifiers;
    if (keystroke.key == "f6" && m.shift && !m.control && !m.alt && !m.platform)
        || keymap.matches_workbench_shortcut(keystroke)
        || m.platform
    {
        return None;
    }
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let with_alt = |seq: &[u8]| {
        let mut out = Vec::with_capacity(seq.len() + usize::from(m.alt));
        if m.alt {
            out.push(0x1b);
        }
        out.extend_from_slice(seq);
        out
    };
    let key = keystroke.key.as_str();
    if let Some(&(_, prefix, ch)) = CSI_KEYS.iter().find(|&&(k, _, _)| k == key) {
        let p = if prefix == 0 {
            if app_cursor { b'O' } else { b'[' }
        } else {
            prefix
        };
        return Some(if modifier > 1 {
            format!("\x1b[1;{modifier}{}", ch as char).into_bytes()
        } else {
            vec![0x1b, p, ch]
        });
    }
    if let Some(&(_, n)) = TILDE_KEYS.iter().find(|&&(k, _)| k == key) {
        return Some(if modifier > 1 {
            format!("\x1b[{n};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        });
    }
    let lit: Option<&[u8]> = match key {
        "space" => Some(if m.control { b"\0" } else { b" " }),
        "enter" => Some(b"\r"),
        "backspace" => Some(b"\x7f"),
        "tab" => Some(if m.shift { b"\x1b[Z" } else { b"\t" }),
        "escape" => Some(b"\x1b"),
        _ => None,
    };
    if let Some(seq) = lit {
        return Some(with_alt(seq));
    }
    if m.control {
        let [b] = *keystroke.key.as_bytes() else {
            return None;
        };
        let ctrl = match b.to_ascii_lowercase() {
            b'a'..=b'z' => b - b'a' + 1,
            b'['..=b'_' => b - 0x40,
            _ => return None,
        };
        return Some(with_alt(&[ctrl]));
    }
    if let Some(text) = keystroke.key_char.as_ref() {
        return Some(with_alt(text.as_bytes()));
    }
    if m.alt && keystroke.key.len() == 1 && keystroke.key.is_ascii() {
        let b = keystroke.key.as_bytes()[0];
        return Some(vec![0x1b, if m.shift { b.to_ascii_uppercase() } else { b }]);
    }
    None
}

impl Render for TerminalSession {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_focus_tracking(window, cx);
        let restartable = matches!(
            self.status,
            TerminalStatus::Exited(_) | TerminalStatus::Failed(_)
        );
        let status: SharedString = match &self.status {
            TerminalStatus::Failed(s) => s.clone().into(),
            status => status.label(),
        };
        let cursor = if self.rt.ctrl_held && self.rt.hovered_link.is_some() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        let out = div()
            .id("terminal-output")
            .key_context("TerminalSession")
            .track_focus(&self.focus_handle)
            .tab_index(0);
        let out = out.flex_1().min_h_0().overflow_hidden().relative();
        let out = out.p(px(chrome::INSET)).bg(theme::canvas()).cursor(cursor);
        let output = out
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(TerminalElement {
                session: cx.entity(),
            })
            .when_some(self.rt.clipboard_notice, |out, notice| {
                let t = chrome_pill().absolute().top(px(chrome::SMALL_GAP));
                let t = t
                    .right(px(chrome::SMALL_GAP))
                    .max_w(px(chrome::TOOLTIP_MAX_WIDTH));
                let t = t.px(px(chrome::INSET)).py(px(chrome::SMALL_GAP));
                let t = t.text_size(px(chrome::CHROME_TEXT_SIZE));
                let t = t.line_height(px(chrome::CHROME_LINE_HEIGHT));
                out.child(t.truncate().child(notice.info().0))
            });
        let bar_h = px(chrome::CONTROL_HEIGHT + chrome::SMALL_GAP * 2.0);
        let root = div()
            .id("terminal-session")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col();
        root.bg(theme::canvas()).child(output).when(
            restartable || matches!(self.status, TerminalStatus::Starting),
            |panel| {
                let bar = div().h(bar_h).px(px(chrome::CONTENT_INSET)).flex_shrink_0();
                let bar = bar.flex().items_center().gap(px(chrome::GAP));
                let bar = bar
                    .border_t_1()
                    .border_color(theme::edge_soft())
                    .bg(theme::floor());
                let bar = bar
                    .font_family(theme::mono())
                    .text_size(px(chrome::DETAIL_TEXT_SIZE));
                panel.child(bar.text_color(theme::ash()).child(trunc(status)).when(
                    restartable,
                    |bar| {
                        let btn = action_button("restart-terminal", "Restart terminal", true);
                        bar.child(btn.on_click(cx.listener(|s, _, w, cx| {
                            s.restart(cx);
                            w.focus(&s.focus_handle);
                        })))
                    },
                ))
            },
        )
    }
}

impl TerminalView {
    fn tab_list(&self, entries: Vec<TabEntry>, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.dropdowns[DropdownKind::TabList as usize].open;
        let (count, active_id) = (entries.len(), self.tabs.get(self.active).map(|t| t.id));
        let icon = if open {
            "icons/chevron-up.svg"
        } else {
            "icons/chevron-down.svg"
        };
        let trigger = icon_button(
            "tab-list",
            icon,
            chrome::ICON_SIZE,
            chrome::TAB_LIST_BUTTON,
            true,
        )
        .when(open, |b| b.bg(theme::selection()))
        .tooltip(lazy_tooltip(move || format!("Open tabs · {count}").into()))
        .on_click(cx.listener(|v, _, w, cx| {
            let next = !v.dropdowns[DropdownKind::TabList as usize].open;
            v.set_dropdown_open(DropdownKind::TabList, next, w, cx);
        }));
        self.dropdown_host(
            DropdownKind::TabList,
            trigger,
            move |v, cx| v.tab_list_menu(entries, active_id, cx).into_any_element(),
            cx,
        )
    }

    fn tab_list_menu(
        &self,
        entries: Vec<TabEntry>,
        active_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let menu = self.dropdown_menu(
            "tab-list-menu",
            DropdownKind::TabList,
            chrome::TAB_LIST_MENU_WIDTH,
            cx,
        );
        menu.max_h(px(chrome::MENU_MAX_HEIGHT))
            .overflow_y_scroll()
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    v.set_dropdown_open(DropdownKind::TabList, false, w, cx);
                }
            }))
            .children(entries.into_iter().map(|entry| {
                let (id, cur) = (entry.id, active_id == Some(entry.id));
                let ic = if cur { theme::focus() } else { theme::ash() };
                let row = option_row(("tab-list-item", id), cur)
                    .group("tab-list-item")
                    .w_full();
                let row = row.pl(px(chrome::COMPACT_GAP)).pr(px(4.0)).tab_index(0);
                let close = close_btn(("tab-list-close", id), 22.0, None, true)
                    .tooltip(text_tooltip("Close tab"))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        cx.stop_propagation();
                        v.close_tab(id, w, cx);
                        if v.close_pending {
                            v.dropdowns[DropdownKind::TabList as usize].open = false;
                            cx.notify();
                        } else if v.tabs.len() <= 1 {
                            v.set_dropdown_open(DropdownKind::TabList, false, w, cx);
                        }
                    }))
                    .child(close_x("tab-list-item", theme::smoke(), theme::ash()));
                row.focus_visible(|r| r.border_color(theme::focus()))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.dropdowns[DropdownKind::TabList as usize].open = false;
                        v.select_tab(id, w, cx);
                    }))
                    .child(icon_svg(entry.icon, chrome::ICON_SIZE, ic))
                    .child(trunc(entry.label))
                    .when(entry.attention, |r| r.child(attention_mark()))
                    .when(cur, |r| r.child(check_mark()))
                    .child(close)
            }))
    }
}

#[derive(Clone)]
enum TabMenuKind {
    Terminal,
    Agy,
    Codex,
    File(PathBuf),
    Diff,
}

#[derive(Clone)]
pub(super) enum TabTooltip {
    Terminal(SharedString, SharedString, bool),
    Agy(SharedString, bool, bool),
    Codex(SharedString, bool, bool),
    File(SharedString),
    Diff(SharedString),
}

impl TabTooltip {
    pub(super) fn format(&self, suffix: Option<&'static str>) -> SharedString {
        let mut out = match self {
            Self::Terminal(title, status, attention) => {
                let tail = if *attention {
                    " · Needs attention"
                } else {
                    ""
                };
                format!("{title} · {status}{tail}")
            }
            Self::Agy(title, working, attention) => {
                let status = if *attention {
                    "Needs attention"
                } else if *working {
                    "Working"
                } else {
                    "Antigravity"
                };
                format!("{title} · {status}")
            }
            Self::Codex(title, working, attention) => {
                let status = if *attention {
                    "Needs attention"
                } else if *working {
                    "Working"
                } else {
                    "Codex"
                };
                format!("{title} · {status}")
            }
            Self::File(path) if suffix.is_none() => return path.clone(),
            Self::File(path) => path.to_string(),
            Self::Diff(title) => format!("{title} · Read-only diff"),
        };
        if let Some(extra) = suffix {
            out.push_str(" · ");
            out.push_str(extra);
        }
        out.into()
    }
}

#[derive(Clone)]
struct TabEntry {
    id: u64,
    label: SharedString,
    tooltip: TabTooltip,
    icon: &'static str,
    status: Option<(SharedString, Rgba)>,
    shown: bool,
    attention: bool,
    kind: TabMenuKind,
}

impl EventEmitter<TerminalPanelEvent> for TerminalView {}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_content = self
            .tabs
            .get(self.active)
            .filter(|_| self.grid.is_single())
            .map(|t| self.agent_content(t, cx));
        let (mut term_idx, single_pane) = (0, self.grid.is_single());
        let entries: Vec<TabEntry> = self
            .tabs
            .iter()
            .filter(|t| self.worker_owner(t.id).is_none())
            .map(|t| self.build_tab_entry(t, &mut term_idx, single_pane, cx))
            .collect();
        let can_close_others = entries.len() > 1;
        let close_hint = Keymap::global(cx).hint(Shortcut::CloseTerminal);
        let tabs: Vec<_> = entries
            .iter()
            .map(|e| {
                let rename = self
                    .rename
                    .as_ref()
                    .filter(|r| r.0 == e.id)
                    .map(|r| r.1.clone());
                workspace_tab(
                    e,
                    self.tabs.get(self.active).is_some_and(|t| t.id == e.id),
                    can_close_others,
                    rename,
                    &close_hint,
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let panes = (!single_pane && !self.tabs.is_empty()).then(|| self.pane_grid(&entries, cx));
        let layout_picker = self.layout_picker(cx);
        let body = (!self.tabs.is_empty()).then(|| {
            let content = match (panes, active_content) {
                (Some(panes), _) => panes,
                (None, Some(c)) => flex_fill().child(c).into_any_element(),
                (None, None) => div().flex_1().into_any_element(),
            };
            self.snap_host(content, cx)
        });
        let can_add = self.terminal_count() < MAX_TERMINAL_TABS;
        let new_menu_open = self.dropdowns[DropdownKind::NewTabMenu as usize].open;
        let shell_name = TerminalShell::global(cx).label();
        let strip = div()
            .id("terminal-tabs")
            .flex_initial()
            .min_w_0()
            .h_full()
            .overflow_x_scroll();
        let new_trigger = icon_button(
            "new-terminal",
            "icons/plus.svg",
            14.0,
            chrome::TAB_LIST_BUTTON,
            true,
        )
        .debug_selector(|| "new-terminal".into())
        .when(new_menu_open, |b| b.bg(theme::selection()))
        .tooltip(text_tooltip("New tab"))
        .on_click(cx.listener(|v, _, w, cx| {
            let next = !v.dropdowns[DropdownKind::NewTabMenu as usize].open;
            v.set_dropdown_open(DropdownKind::NewTabMenu, next, w, cx);
        }));
        let new_btn = div()
            .relative()
            .flex_shrink_0()
            .on_children_prepainted(cx.processor(|v, b: Vec<Bounds<Pixels>>, _, _| {
                v.dropdowns[DropdownKind::NewTabMenu as usize].bounds = b.first().copied();
            }))
            .child(new_trigger)
            .when(new_menu_open, |w| {
                let selected = self.new_tab_menu_selected;
                let menu = self
                    .dropdown_menu("new-tab-menu", DropdownKind::NewTabMenu, 204.0, cx)
                    .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                        match e.keystroke.key.as_str() {
                            "escape" => {
                                cx.stop_propagation();
                                v.set_dropdown_open(DropdownKind::NewTabMenu, false, w, cx);
                            }
                            "up" => {
                                cx.stop_propagation();
                                let first = usize::from(!can_add);
                                v.new_tab_menu_selected =
                                    v.new_tab_menu_selected.saturating_sub(1).max(first);
                                cx.notify();
                            }
                            "down" => {
                                cx.stop_propagation();
                                v.new_tab_menu_selected = (v.new_tab_menu_selected + 1).min(2);
                                cx.notify();
                            }
                            "enter" => {
                                cx.stop_propagation();
                                let pick = v.new_tab_menu_selected;
                                v.set_dropdown_open(DropdownKind::NewTabMenu, false, w, cx);
                                match pick {
                                    0 if can_add => v.add_tab(w, cx),
                                    1 => v.add_agy_tab(w, cx),
                                    2 => v.add_codex_tab(w, cx),
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        option_row("new-tab-shell", selected == 0)
                            .w_full()
                            .px(px(8.0))
                            .when(!can_add, |r| r.opacity(0.45))
                            .on_click_if(
                                can_add,
                                cx.listener(|v, _, w, cx| {
                                    v.set_dropdown_open(DropdownKind::NewTabMenu, false, w, cx);
                                    v.add_tab(w, cx);
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(icon_svg("icons/terminal.svg", 14.0, theme::ash()))
                                    .child(div().flex_1().min_w_0().truncate().child(shell_name)),
                            ),
                    )
                    .child(
                        option_row("new-tab-agy", selected == 1)
                            .w_full()
                            .px(px(8.0))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.set_dropdown_open(DropdownKind::NewTabMenu, false, w, cx);
                                v.add_agy_tab(w, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(icon_svg("icons/antigravity.svg", 14.0, theme::focus()))
                                    .child(
                                        div().flex_1().min_w_0().truncate().child("Antigravity"),
                                    ),
                            ),
                    )
                    .child(
                        option_row("new-tab-codex", selected == 2)
                            .debug_selector(|| "new-tab-codex".into())
                            .w_full()
                            .px(px(8.0))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.set_dropdown_open(DropdownKind::NewTabMenu, false, w, cx);
                                v.add_codex_tab(w, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(icon_svg(codex::ICON, 14.0, theme::focus()))
                                    .child(div().flex_1().min_w_0().truncate().child("Codex")),
                            ),
                    );
                let popup = anchored()
                    .anchor(Corner::TopLeft)
                    .snap_to_window()
                    .child(menu);
                let pos = div()
                    .absolute()
                    .top(px(chrome::TAB_LIST_BUTTON + chrome::MENU_GAP))
                    .left_0();
                w.child(pos.child(deferred(popup).with_priority(1)))
            });
        let hdr = div()
            .h(px(chrome::HEADER_HEIGHT))
            .pr(px(8.0))
            .flex_shrink_0();
        let hdr = hdr.flex().items_center().gap(px(chrome::SMALL_GAP));
        let hdr = hdr
            .bg(theme::floor())
            .border_b_1()
            .border_color(theme::edge_soft());
        let root = div()
            .id("workspace-terminal")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col();
        root.relative()
            .bg(theme::canvas())
            .child(
                hdr.child(strip.flex().items_center().children(tabs))
                    .child(new_btn)
                    .child(div().flex_1())
                    .child(layout_picker)
                    .when(entries.len() > 1, |h| h.child(self.tab_list(entries, cx))),
            )
            .when_some(body, |p, body| p.child(body))
            .children(self.worker_modal(cx))
            .when(self.tabs.is_empty(), |p| {
                p.child(pane_placeholder("Open a file or create a terminal"))
            })
    }
}

impl TerminalView {
    fn build_tab_entry(
        &self,
        tab: &WorkspaceTab,
        term_idx: &mut usize,
        single_pane: bool,
        cx: &gpui::App,
    ) -> TabEntry {
        let (label, tooltip, icon, status, attention, kind) = match &tab.content {
            TabContent::Terminal(session) => {
                *term_idx += 1;
                let s = session.read(cx);
                let osc = s.engine.title().trim();
                let label: SharedString =
                    s.rt.custom_title
                        .clone()
                        .unwrap_or_else(|| tab_label(osc, &s.rt.shell, *term_idx))
                        .into();
                let status_label = s.status.label();
                let color = match s.status {
                    TerminalStatus::Starting => theme::working(),
                    TerminalStatus::Failed(_) => theme::error(),
                    _ => theme::ash(),
                };
                let title: SharedString = if s.rt.custom_title.is_some() || osc.is_empty() {
                    label.clone()
                } else {
                    osc.to_owned().into()
                };
                let badge = matches!(
                    s.status,
                    TerminalStatus::Failed(_) | TerminalStatus::Exited(_)
                )
                .then_some((status_label.clone(), color));
                let tip = TabTooltip::Terminal(title, status_label, s.rt.needs_attention);
                (
                    label,
                    tip,
                    "icons/terminal.svg",
                    badge,
                    s.rt.needs_attention,
                    TabMenuKind::Terminal,
                )
            }
            TabContent::Agy(pane) => {
                let p = pane.read(cx);
                let label = p.title();
                let working = p.is_working();
                let attention = p.needs_attention() || self.worker_attention(tab.id, cx);
                let tip = TabTooltip::Agy(label.clone(), working, attention);
                let badge = working.then_some((SharedString::new_static("●"), theme::modified()));
                (
                    label,
                    tip,
                    "icons/antigravity.svg",
                    badge,
                    attention,
                    TabMenuKind::Agy,
                )
            }
            TabContent::Codex(pane) => {
                let p = pane.read(cx);
                let label = p.title();
                let working = p.is_working();
                let attention = p.needs_attention() || self.worker_attention(tab.id, cx);
                let tip = TabTooltip::Codex(label.clone(), working, attention);
                (
                    label,
                    tip,
                    codex::ICON,
                    working.then_some((SharedString::new_static("●"), theme::modified())),
                    attention,
                    TabMenuKind::Codex,
                )
            }
            TabContent::File {
                path,
                path_display,
                tab,
            } => {
                let icon = match tab {
                    FileTab::Image(_) => "icons/image.svg",
                    FileTab::Editor(_) => "icons/file-code.svg",
                };
                let dirty = tab
                    .editor()
                    .is_some_and(|e| e.read(cx).is_dirty())
                    .then_some((SharedString::new_static("●"), theme::ash()));
                let label = dispatch_file_tab!(tab, v => v.read(cx).title()).into();
                let tip = TabTooltip::File(path_display.clone());
                (
                    label,
                    tip,
                    icon,
                    dirty,
                    false,
                    TabMenuKind::File(path.clone()),
                )
            }
            TabContent::Diff { title, .. } => (
                title.clone(),
                TabTooltip::Diff(title.clone()),
                "icons/diff.svg",
                None,
                false,
                TabMenuKind::Diff,
            ),
        };
        TabEntry {
            id: tab.id,
            label,
            tooltip,
            icon,
            status,
            shown: !single_pane && self.is_shown(tab.id),
            attention,
            kind,
        }
    }
}

fn tab_label(osc_title: &str, shell: &str, index: usize) -> String {
    let raw = osc_title.trim().trim_matches('"');
    let is_exe = raw.len() > 4 && raw[raw.len() - 4..].eq_ignore_ascii_case(".exe");
    if !raw.is_empty() && !is_exe {
        return raw.to_owned();
    }
    let name = terminal_shell::tab_title(if raw.is_empty() { shell } else { raw });
    if index > 1 {
        format!("{name} {index}")
    } else {
        name
    }
}

fn workspace_tab(
    entry: &TabEntry,
    selected: bool,
    can_close_others: bool,
    rename_input: Option<Entity<InputState>>,
    close_hint: &SharedString,
    cx: &mut Context<TerminalView>,
) -> impl IntoElement {
    let id = entry.id;
    let is_terminal = matches!(entry.kind, TabMenuKind::Terminal);
    let dirty = entry
        .status
        .as_ref()
        .is_some_and(|(l, _)| l.as_ref() == "●");
    let (owner, menu_kind, tip, shown, close_hint) = (
        cx.entity(),
        entry.kind.clone(),
        entry.tooltip.clone(),
        entry.shown,
        close_hint.clone(),
    );
    let ic = if selected {
        theme::focus()
    } else {
        theme::ash()
    };
    let icon = icon_svg(entry.icon, chrome::ICON_SIZE, ic).when(!selected, |i| {
        i.group_hover("workspace-tab", |s| s.text_color(theme::bone()))
    });
    let renaming = rename_input.is_some();
    let label = match rename_input {
        Some(input) => div()
            .min_w(px(72.0))
            .flex_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    v.finish_rename(false, w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(Input::new(&input).h(px(24.0)).text_size(px(12.0)))
            .into_any_element(),
        None => trunc(hover_label("workspace-tab", entry.label.clone())).into_any_element(),
    };
    let close_icon = if dirty {
        div()
            .size(px(8.0))
            .rounded_full()
            .bg(theme::ash())
            .into_any_element()
    } else {
        close_x("tab-close", theme::ash(), theme::bone()).into_any_element()
    };
    let close = close_btn(
        ("close-terminal-tab", id),
        22.0,
        Some("workspace-tab"),
        selected || dirty,
    )
    .group("tab-close")
    .tab_index(0)
    .focus_visible(|b| {
        b.visible()
            .bg(theme::panel_hover())
            .text_color(theme::focus())
    })
    .on_click(cx.listener(move |v, _, w, cx| {
        cx.stop_propagation();
        v.close_tab(id, w, cx);
    }))
    .tooltip(lazy_tooltip(move || {
        format!("Close tab · {close_hint}").into()
    }))
    .child(close_icon);
    let base = tab_surface(("terminal-tab", id), selected, shown)
        .group("workspace-tab")
        .h_full();
    let base = base
        .max_w(px(chrome::TAB_MAX_WIDTH))
        .min_w(px(chrome::TAB_MIN_WIDTH));
    let base = base
        .pl(px(chrome::TAB_INSET))
        .pr(px(chrome::SMALL_GAP))
        .pt(px(2.0));
    let base = base
        .gap(px(chrome::COMPACT_GAP))
        .text_size(px(12.0))
        .cursor_pointer();
    let tab = base
        .debug_selector(move || format!("terminal-tab-{id}"))
        .when(selected, |t| t.bg(theme::canvas()))
        .when(!selected, |t| t.hover(|t| t.bg(theme::panel_hover())))
        .tooltip(lazy_tooltip(move || {
            tip.format((shown && !selected).then_some("In a pane"))
        }))
        .when(!renaming, |t| {
            let drag = grid::PaneDrag(id, entry.label.clone(), entry.icon);
            t.on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
        })
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |v, _, w, cx| {
                cx.stop_propagation();
                v.close_tab(id, w, cx);
            }),
        )
        .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
            v.select_tab(id, w, cx);
            if is_terminal && e.click_count() == 2 {
                v.begin_rename_tab(id, w, cx);
            }
        }))
        .child(icon)
        .child(label)
        .when(entry.attention, |t| t.child(attention_mark()))
        .when_some(
            entry.status.as_ref().filter(|(l, _)| l.as_ref() != "●"),
            |t, (s, c)| t.child(status_badge(s.clone(), *c).max_w(px(70.0)).truncate()),
        )
        .child(close);
    let wrap = div()
        .id(("workspace-tab-wrap", id))
        .h_full()
        .flex()
        .flex_shrink_0();
    wrap.child(tab.context_menu(move |menu, _, _| {
        tab_context_menu(menu, &owner, id, menu_kind.clone(), can_close_others)
    }))
}

fn tab_context_menu(
    mut menu: PopupMenu,
    owner: &Entity<TerminalView>,
    id: u64,
    kind: TabMenuKind,
    can_close_others: bool,
) -> PopupMenu {
    match kind {
        TabMenuKind::Terminal => {
            menu = menu
                .item(deferred_menu_item(
                    "Rename tab…",
                    None,
                    owner,
                    move |v, w, cx| {
                        v.select_tab(id, w, cx);
                        v.begin_rename_tab(id, w, cx);
                    },
                ))
                .item(deferred_menu_item(
                    "Restart terminal",
                    None,
                    owner,
                    move |v, w, cx| v.request_restart_tab(id, w, cx),
                ))
                .separator();
        }
        TabMenuKind::Agy => {
            menu = menu
                .item(deferred_menu_item(
                    "New chat",
                    None,
                    owner,
                    move |v, w, cx| {
                        if let Some(tab) = v.tabs.iter().find(|t| t.id == id)
                            && let Some(pane) = tab.content.agy().cloned()
                        {
                            pane.update(cx, |p, cx| p.start_new_chat(w, cx));
                        }
                    },
                ))
                .separator();
        }
        TabMenuKind::Codex => {
            menu = menu
                .item(deferred_menu_item(
                    "New chat",
                    None,
                    owner,
                    move |v, w, cx| {
                        if let Some(TabContent::Codex(pane)) = v
                            .tabs
                            .iter()
                            .find(|tab| tab.id == id)
                            .map(|tab| &tab.content)
                        {
                            let pane = pane.clone();
                            pane.update(cx, |p, cx| p.new_chat(w, cx));
                        }
                    },
                ))
                .separator();
        }
        TabMenuKind::File(path) => {
            let reveal = path.clone();
            menu = menu
                .item(
                    menu_item("Reveal in File Explorer", None)
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                )
                .item(menu_item("Copy path", None).on_click(move |_, _, cx| {
                    let s = path.to_string_lossy().into_owned();
                    cx.write_to_clipboard(ClipboardItem::new_string(s));
                }))
                .separator();
        }
        TabMenuKind::Diff => {}
    }
    menu.item(deferred_menu_item(
        "Close tab",
        None,
        owner,
        move |v, w, cx| v.close_tab(id, w, cx),
    ))
    .item(
        deferred_menu_item("Close other tabs", None, owner, move |v, w, cx| {
            v.close_other_tabs(id, w, cx)
        })
        .disabled(!can_close_others),
    )
}

#[cfg(test)]
mod tests {
    use gpui::Modifiers;

    use super::*;

    fn key(name: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: name.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn workbench_shortcuts_bubble_while_pty_keys_encode_properly() {
        let ctrl_shift = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        for name in ["t", "w", "o", "b", "tab"] {
            assert_eq!(
                terminal_key_bytes(&key(name, None, ctrl_shift), false),
                None
            );
        }
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(terminal_key_bytes(&key("tab", None, ctrl), false), None);
        assert_eq!(terminal_key_bytes(&key("", Some(""), ctrl), false), None);
        assert_eq!(
            terminal_key_bytes(&key("f6", None, Modifiers::default()), false),
            None
        );
        assert_eq!(terminal_key_bytes(&key("f6", None, shift), false), None);
        assert_eq!(
            terminal_key_bytes(&key("c", None, ctrl), false),
            Some(vec![3])
        );
        assert_eq!(
            terminal_key_bytes(&key("tab", None, Modifiers::default()), false),
            Some(vec![9])
        );
        assert_eq!(
            terminal_key_bytes(&key("tab", Some("\t"), shift), false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(&key("up", None, Modifiers::default()), false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(&key("up", None, Modifiers::default()), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(&key("left", None, ctrl), true),
            Some(b"\x1b[1;5D".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(&key("x", Some("x"), alt), false),
            Some(b"\x1bx".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(&key("enter", None, alt), false),
            Some(b"\x1b\r".to_vec())
        );
    }

    #[gpui::test]
    async fn tab_list_dropdown_closes_when_tabs_drop_to_one(cx: &mut gpui::TestAppContext) {
        let dir = crate::services::test_support::TestDir::new("terminal-tablist");
        cx.update(gpui_component::init);
        let root = dir.0.clone();
        let (view, vcx) = cx.add_window_view(move |_, cx| TerminalView::new(root, cx));

        vcx.update_window_entity(&view, |v, w, cx| {
            v.add_tab(w, cx);
            assert_eq!(v.tabs.len(), 2);
            v.set_dropdown_open(DropdownKind::TabList, true, w, cx);
            assert!(v.dropdowns[DropdownKind::TabList as usize].open);

            let second_id = v.tabs[1].id;
            v.remove_tab(second_id, w, cx);
            assert_eq!(v.tabs.len(), 1);
            assert!(!v.dropdowns[DropdownKind::TabList as usize].open);

            v.add_tab(w, cx);
            assert_eq!(v.tabs.len(), 2);
            assert!(!v.dropdowns[DropdownKind::TabList as usize].open);
        });
        vcx.run_until_parked();

        // Verify TerminalSession is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        let mut saw_terminal = false;
        for _ in 0..12 {
            vcx.update(|w, _| w.focus_next());
            vcx.update_window_entity(&view, |v, w, cx| {
                if let Some(s) = v.tabs[v.active].content.terminal() {
                    saw_terminal |= s.read(cx).focus_handle.is_focused(w);
                }
            });
        }
        assert!(saw_terminal, "TerminalSession must be reachable via Tab");
    }

    #[gpui::test]
    async fn terminal_session_clears_stuck_drag_and_selection_on_blur(
        cx: &mut gpui::TestAppContext,
    ) {
        struct Host {
            session: Entity<TerminalSession>,
            other: FocusHandle,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .child(self.session.clone())
                    .child(div().id("other-pane").track_focus(&self.other).size_4())
            }
        }

        let dir = crate::services::test_support::TestDir::new("terminal-selection");
        cx.update(gpui_component::init);
        let root = dir.0.clone();
        let (host, vcx) = cx.add_window_view(move |_, cx| Host {
            session: cx.new(|cx| TerminalSession::new(root, TerminalSize::default(), cx)),
            other: cx.focus_handle(),
        });
        let session = vcx.read_entity(&host, |h, _| h.session.clone());
        let other = vcx.read_entity(&host, |h, _| h.other.clone());

        vcx.update(|w, cx| {
            w.activate_window();
            cx.activate(true);
        });
        vcx.simulate_keystrokes("f9");
        vcx.update_window_entity(&session, |s, w, cx| {
            s.engine.feed(b"hello world\r\n");
            s.engine.select_all();
            assert!(s.engine.selected_text().is_some());
            s.rt.selecting = true;
            let move_ev = gpui::MouseMoveEvent {
                position: gpui::point(px(20.0), px(20.0)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            };
            s.on_mouse_move(&move_ev, w, cx);
            assert!(!s.rt.selecting);
            w.focus(&s.focus_handle);
            cx.notify();
        });
        vcx.simulate_keystrokes("f9");

        // Moving focus to another pane blurs the terminal and clears its selection.
        vcx.update(|w, _| w.focus(&other));
        vcx.simulate_keystrokes("f9");
        vcx.read_entity(&session, |s, _| {
            assert!(s.engine.selected_text().is_none());
        });

        // In mouse-tracking mode, a plain left click clears a prior selection.
        vcx.update_window_entity(&session, |s, w, cx| {
            s.engine.feed(b"\x1b[?1000h");
            assert!(s.engine.modes().mouse_tracking);
            s.engine.select_all();
            assert!(s.engine.selected_text().is_some());
            let down_ev = gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: gpui::point(px(20.0), px(20.0)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            s.on_mouse_down(&down_ev, w, cx);
            assert!(s.engine.selected_text().is_none());
        });
    }
}
