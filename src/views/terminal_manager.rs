//! Project ownership and terminal navigation; shells and persistence run off the UI thread.

use std::{
    fmt::Display,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, CursorStyle, Div, ElementId,
    Entity, EntityId, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, PathPromptOptions, Pixels, PromptLevel, Render, Rgba,
    ScrollHandle, SharedString, Stateful, Subscription, Svg, Task, Window, WindowBounds,
    WindowControlArea, actions, anchored, deferred, div, prelude::*, px, rgba,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::{InputEvent, InputState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenu},
};

use super::{
    controls::{
        FocusVisible, OnClickIf, action_button, check_mark, deferred_menu_item, detail_text,
        focus_bar, hover_label, icon_button, icon_svg, keyboard_in_use, lazy_tooltip, menu_item,
        pane_placeholder, popup_shell, text_tooltip, watch_keyboard, watch_pointer,
    },
    create_project::{CreateProjectDialog, CreateProjectEvent},
    file_editor::FileEditor,
    project_panels::{FilesPanel, GitPanel, ProjectPanelEvent, filter_field},
    settings::{SettingsEvent, SettingsPanel, SettingsTab},
    shortcuts,
    terminal::{TerminalPanelEvent, TerminalSummary, TerminalView},
};
use crate::{
    fonts,
    services::{
        agent_instructions::{self, AgentInstructions},
        app_update::{self, CheckOutcome, PrepareOutcome, ScheduleOutcome},
        appearance,
        keymap::{self, Keymap, Shortcut, ShortcutGroup},
        paths, project_files,
        project_git::{GitLineStats, GitStatus},
        project_root::{self, ProjectRoot},
        terminal_font::{self, AgentFont, TerminalFont, TypographyConfig},
        terminal_shell::{self, TerminalShell},
        terminal_workspace::TerminalWorkspace,
        window_state::{self, SavedWindow, WindowMode},
    },
    theme::{self, terminal_manager as chrome},
};

const APPEARANCE_SAVE_ERROR: &str =
    "The theme changed, but its preference could not be saved. Choose the theme again to retry.";
const PREFERENCES_SAVE_ERROR: &str =
    "A setting changed, but it could not be saved. Change a setting again to retry.";
const UPDATE_LAYOUT_ERROR: &str = "Zeod needs to save the latest layout before restarting. Resolve the layout warning and try again.";
const SAVE_FAIL_ERROR: &str =
    "Layout changes could not be saved. Check storage access and choose Retry save.";

const PREF_COUNT: usize = 6;

/// `(filename, log_label, load_error_notice)` indexed by `PrefSlot`.
const PREF_META: [(&str, &str, &str); PREF_COUNT] = [
    (
        "appearance.json",
        "Appearance",
        "The saved theme could not be read. Choose a theme to save a new preference.",
    ),
    (
        terminal_font::TYPOGRAPHY_FILE_NAME,
        "Typography",
        "The saved font preferences could not be read. Choose a font to save a new preference.",
    ),
    (
        "terminal-shell.json",
        "Terminal shell",
        "The saved terminal shell could not be read. Choose a shell in Settings to save a new preference.",
    ),
    (
        "keybindings.json",
        "Shortcut",
        "The saved shortcuts could not be read. Change a shortcut to save a new set.",
    ),
    (
        "project-root.json",
        "Projects folder",
        "The saved projects folder could not be read. Choose a folder in Settings to save a new preference.",
    ),
    (
        agent_instructions::META_FILE_NAME,
        "Agent instructions",
        "The saved Zeod AGENTS.md instructions could not be read. Edit instructions in Settings to save a new copy.",
    ),
];

actions!(
    terminal_manager,
    [
        AddProject,
        NewTerminal,
        CloseTerminal,
        NextTerminal,
        PreviousTerminal,
        NextProject,
        PreviousProject,
        ToggleProjects,
        FocusProjects,
        OpenSettings
    ]
);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SidebarTab {
    Projects,
    #[default]
    Files,
    Git,
}

#[derive(Clone)]
enum PendingClose {
    Window,
    Project(PathBuf),
    UpdateRestart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseMode {
    Window,
    Update,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum UpdateState {
    Checking,
    Current,
    Available(String),
    Downloading,
    Prepared(String),
    Scheduling,
    #[default]
    Unavailable,
    Error(String),
}

#[derive(Clone, Copy)]
enum PrefSlot {
    Appearance,
    Typography,
    Shell,
    Keymap,
    ProjectRoot,
    AgentInstructions,
}

type StatusGit = (
    SharedString,
    Option<usize>,
    Option<(usize, usize)>,
    Option<GitLineStats>,
);

#[derive(Default)]
struct ManagerState {
    project_query: String,
    notice: Option<String>,
    restore_warning: Option<String>,
    save_failed: bool,
    picker_pending: bool,
    prompt_pending: bool,
    saving: bool,
    resizing_sidebar: bool,
    _save_debounce: Option<Task<()>>,
    revision: u64,
    saved_revision: u64,
    close_after_save: Option<CloseMode>,
    selector_open: bool,
    selector_bounds: Option<Bounds<Pixels>>,
    selector_selected: usize,
    pref_revs: [u64; PREF_COUNT],
    pref_saved: [u64; PREF_COUNT],
    pref_saving: bool,
    resume_create_after_settings: bool,
    project_root_updated_in_settings: bool,
    discard_on_close: bool,
    pending_close: Option<PendingClose>,
    update_state: UpdateState,
    update_generation: u64,
    window_bounds: Option<SavedWindow>,
    _window_save_task: Option<Task<()>>,
}

struct ProjectTerminals {
    name: SharedString,
    path_display: SharedString,
    path_lower: String,
    terminal: Entity<TerminalView>,
    files: Entity<FilesPanel>,
    git: Entity<GitPanel>,
    sidebar_tab: SidebarTab,
    project_kind: Option<&'static str>,
    _subscriptions: [Subscription; 4],
}

pub(crate) struct TerminalManager {
    workspace: Option<TerminalWorkspace>,
    projects: Vec<ProjectTerminals>,
    storage_path: PathBuf,
    focus_handle: FocusHandle,
    sidebar_focus: FocusHandle,
    sidebar_width: f32,
    project_filter: Entity<InputState>,
    selector_focus: FocusHandle,
    selector_trigger_focus: FocusHandle,
    selector_scroll: ScrollHandle,
    project_tabs_scroll: ScrollHandle,
    project_list_scroll: ScrollHandle,
    settings: Option<(Entity<SettingsPanel>, Subscription)>,
    create_project: Option<(Entity<CreateProjectDialog>, Subscription)>,
    s: ManagerState,
    _subscriptions: [Subscription; 2],
}

impl TerminalManager {
    pub(crate) fn bind_keys(cx: &mut App) {
        shortcuts::bind_group(cx, ShortcutGroup::Workbench);
        SettingsPanel::bind_keys(cx);
        CreateProjectDialog::bind_keys(cx);
        shortcuts::disable_terminal_tab_navigation(cx);
        watch_keyboard(cx);
    }

    fn click(
        cx: &mut Context<Self>,
        f: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |v, _, w, cx| f(v, w, cx))
    }

    fn spawn_ui<T: 'static>(
        w: &mut Window,
        cx: &mut Context<Self>,
        fut: impl Future<Output = T> + 'static,
        on_done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        cx.spawn_in(w, async move |view, cx| {
            let value = fut.await;
            let _ = cx.update(|w, cx| {
                let _ = view.update(cx, |v, cx| on_done(v, value, w, cx));
            });
        })
    }

    fn spawn_bg<T: Send + 'static>(
        w: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> T + Send + 'static,
        on_done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let task = cx.background_executor().spawn(async move { work() });
        Self::spawn_ui(w, cx, task, on_done).detach();
    }

    pub(crate) fn new(
        initial: PathBuf,
        requested_project: Option<PathBuf>,
        storage_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lp = storage_path.clone();
        let load = move || {
            let p = |slot: PrefSlot| lp.with_file_name(PREF_META[slot as usize].0);
            let config_dir = agent_instructions::config_dir_from_storage(&lp);
            (
                TerminalWorkspace::load(&lp, &initial),
                appearance::load(&p(PrefSlot::Appearance)),
                terminal_font::load_typography(&config_dir),
                terminal_shell::load(&p(PrefSlot::Shell)),
                keymap::load(&p(PrefSlot::Keymap)),
                project_root::load(&p(PrefSlot::ProjectRoot)),
                agent_instructions::load(&config_dir),
            )
        };
        Self::spawn_bg(
            window,
            cx,
            load,
            move |v, ((mut ws, warn), app, typography, sh, km, pr, instructions), w, cx| {
                if let Some(a) = v.check_pref(PrefSlot::Appearance, app) {
                    theme::set_appearance(a);
                    FileEditor::apply_appearance(cx);
                }
                if let Some(mut typo) = v.check_pref(PrefSlot::Typography, typography) {
                    if !fonts::is_installed(cx, &typo.terminal.family) {
                        v.add_notice(&format!(
                            "The terminal font “{}” is not installed, so terminals use {}.",
                            typo.terminal.family,
                            terminal_font::DEFAULT_FAMILY
                        ));
                        typo.terminal = typo
                            .terminal
                            .with_family(terminal_font::DEFAULT_FAMILY.into());
                    }
                    v.apply_font(typo.terminal, cx);
                    if typo.agent.family != terminal_font::AGENT_FAMILY
                        && !fonts::is_installed(cx, &typo.agent.family)
                    {
                        v.add_notice(
                            "The selected agent font is unavailable. Using the default family.",
                        );
                        typo.agent.family = terminal_font::AGENT_FAMILY.into();
                    }
                    cx.set_global(AgentFont(typo.agent));
                }
                if let Some(inst) = v.check_pref(PrefSlot::AgentInstructions, instructions) {
                    cx.set_global(inst);
                }
                if let Some(mut s) = v.check_pref(PrefSlot::Shell, sh) {
                    if !terminal_shell::is_available(&s) {
                        v.add_notice(&format!(
                        "The saved shell “{}” is no longer installed, so new terminals use the system default.",
                        s.label()
                    ));
                        s = TerminalShell::default();
                    }
                    cx.set_global(s);
                }
                if let Some(k) = v.check_pref(PrefSlot::Keymap, km) {
                    v.apply_keymap(k, cx);
                }
                if let Some(root) = v.check_pref(PrefSlot::ProjectRoot, pr) {
                    cx.set_global(root);
                }
                let mutated = requested_project.is_some();
                if let Some(dir) = requested_project {
                    ws.insert_project(dir);
                }
                v.s.restore_warning = warn;
                let layouts = ws.projects.clone();
                v.workspace = Some(ws);
                for p in layouts {
                    v.push_terminal(p.path, p.tab_count, p.active_tab, w, cx);
                }
                v.resize(w, cx);
                v.focus_active(w, cx);
                if mutated {
                    v.start_save(w, cx);
                } else {
                    v.s.saved_revision = v.s.revision;
                }
                cx.notify();
            },
        );

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let project_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Find project…"));
        let filter_sub = cx.subscribe(&project_filter, |v, input, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                v.s.project_query = input.read(cx).value().to_lowercase();
                cx.notify();
            }
        });
        let bounds_sub = cx.observe_window_bounds(window, |v, w, cx| v.resize(w, cx));
        let mut manager = Self {
            workspace: None,
            projects: Vec::new(),
            storage_path,
            focus_handle,
            sidebar_focus: cx.focus_handle().tab_stop(true),
            sidebar_width: chrome::SIDEBAR_WIDTH,
            project_filter,
            selector_focus: cx.focus_handle(),
            selector_trigger_focus: cx.focus_handle().tab_stop(true),
            selector_scroll: ScrollHandle::new(),
            project_tabs_scroll: ScrollHandle::new(),
            project_list_scroll: ScrollHandle::new(),
            settings: None,
            create_project: None,
            s: ManagerState {
                revision: 1,
                window_bounds: Self::capture_window_bounds(window, None),
                ..Default::default()
            },
            _subscriptions: [filter_sub, bounds_sub],
        };
        manager.check_for_updates(window, cx);
        manager
    }

    fn is_scheduling(&self) -> bool {
        self.s.update_state == UpdateState::Scheduling
    }

    fn interaction_locked(&self) -> bool {
        self.is_scheduling() || self.settings.is_some() || self.create_project.is_some()
    }

    fn layout_blocked(&self) -> bool {
        self.s.restore_warning.is_some() || self.s.save_failed
    }

    fn is_available(&self) -> bool {
        self.workspace.is_some()
            && !self.s.prompt_pending
            && self.s.close_after_save.is_none()
            && !self.interaction_locked()
    }

    fn has_unsaved_files(&self, cx: &App) -> bool {
        self.projects.iter().any(|p| {
            let t = p.terminal.read(cx);
            t.has_dirty_files(cx) || t.has_saving_files(cx)
        })
    }

    fn has_running_sessions(&self, cx: &App) -> bool {
        self.projects
            .iter()
            .any(|p| p.terminal.read(cx).has_running_sessions(cx))
    }

    fn project_for(&self, id: EntityId) -> Option<&ProjectTerminals> {
        self.projects.iter().find(|p| p.terminal.entity_id() == id)
    }

    fn active_project(&self) -> Option<&ProjectTerminals> {
        self.workspace
            .as_ref()
            .and_then(|w| self.projects.get(w.active))
    }

    fn on_term(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TerminalView, &mut Context<TerminalView>),
    ) {
        if !self.interaction_locked()
            && let Some(p) = self.active_project()
        {
            p.terminal.update(cx, f);
        }
    }

    fn check_for_updates(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.s.update_state,
            UpdateState::Checking | UpdateState::Downloading | UpdateState::Scheduling
        ) {
            return;
        }
        self.s.update_generation = self.s.update_generation.wrapping_add(1);
        let gen_id = self.s.update_generation;
        self.s.update_state = UpdateState::Checking;
        Self::spawn_bg(w, cx, app_update::check_for_update, move |v, r, _, cx| {
            if v.s.update_generation != gen_id {
                return;
            }
            v.s.update_state = match r {
                Ok(CheckOutcome::Current) => UpdateState::Current,
                Ok(CheckOutcome::Available { version }) => UpdateState::Available(version),
                Ok(CheckOutcome::Prepared { version }) => UpdateState::Prepared(version),
                Ok(CheckOutcome::Unavailable) => UpdateState::Unavailable,
                Err(e) => UpdateState::Error(e.message().into()),
            };
            cx.notify();
        });
    }

    fn activate_update_action(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.s.update_state {
            UpdateState::Available(_)
                if !self.is_scheduling() && !self.s.prompt_pending && !self.s.picker_pending =>
            {
                self.s.update_generation = self.s.update_generation.wrapping_add(1);
                let gen_id = self.s.update_generation;
                self.s.update_state = UpdateState::Downloading;
                Self::spawn_bg(w, cx, app_update::prepare_update, move |v, r, w, cx| {
                    if v.s.update_generation != gen_id {
                        return;
                    }
                    match r {
                        Ok(PrepareOutcome::Prepared { version }) => {
                            v.s.update_state = UpdateState::Prepared(version);
                            v.request_update_restart(w, cx);
                        }
                        Ok(PrepareOutcome::Current) => v.s.update_state = UpdateState::Current,
                        Ok(PrepareOutcome::Unavailable) => {
                            v.s.update_state = UpdateState::Unavailable;
                        }
                        Err(e) => v.s.update_state = UpdateState::Error(e.message().into()),
                    }
                    cx.notify();
                });
            }
            UpdateState::Prepared(_) => self.request_update_restart(w, cx),
            UpdateState::Current | UpdateState::Error(_) => self.check_for_updates(w, cx),
            _ => {}
        }
    }

    fn request_update_restart(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.is_available()
            || self.s.picker_pending
            || self.s.pending_close.is_some()
            || !matches!(self.s.update_state, UpdateState::Prepared(_))
        {
            return;
        }
        self.s.discard_on_close = false;
        if self.has_unsaved_files(cx) {
            self.confirm_dirty_close(PendingClose::UpdateRestart, w, cx);
        } else {
            self.finish_close_intent(PendingClose::UpdateRestart, w, cx);
        }
    }

    fn close_after_persist(&mut self, mode: CloseMode, w: &mut Window, cx: &mut Context<Self>) {
        if mode == CloseMode::Update && self.layout_blocked() {
            self.s.notice = Some(UPDATE_LAYOUT_ERROR.into());
            return;
        }
        self.s.close_after_save = Some(mode);
        self.persist(w, cx);
    }

    fn schedule_prepared_update(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let UpdateState::Prepared(version) = self.s.update_state.clone() else {
            self.s.close_after_save = None;
            return;
        };
        self.s.update_state = UpdateState::Scheduling;
        self.s.selector_open = false;
        w.focus(&self.focus_handle);
        cx.notify();
        let ver = version.clone();
        let work = move || app_update::schedule_prepared_update(&ver);
        Self::spawn_bg(w, cx, work, move |v, res, w, cx| {
            let (state, notice) = match res {
                Ok(ScheduleOutcome::Scheduled) => return w.remove_window(),
                Ok(ScheduleOutcome::Unavailable) => (UpdateState::Unavailable, None),
                Ok(ScheduleOutcome::NotPrepared) => (
                    UpdateState::Error(
                        "The prepared update is no longer available. Check for updates and try again."
                            .into(),
                    ),
                    None,
                ),
                Err(e) => (UpdateState::Prepared(version), Some(e.message().into())),
            };
            v.s.update_state = state;
            v.s.notice = notice;
            v.s.close_after_save = None;
            v.s.discard_on_close = false;
            v.s.pending_close = None;
            cx.notify();
        });
    }

    fn add_notice(&mut self, msg: &str) {
        match &mut self.s.notice {
            Some(s) if s.contains(msg) => {}
            Some(s) => {
                s.push(' ');
                s.push_str(msg);
            }
            None => self.s.notice = Some(msg.to_owned()),
        }
    }

    fn remove_notice(&mut self, msg: &str) {
        self.s.notice = self.s.notice.as_deref().and_then(|s| {
            let cleaned = s
                .replace(msg, "")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (!cleaned.is_empty()).then_some(cleaned)
        });
    }

    fn check_pref<T, E: Display>(&mut self, slot: PrefSlot, res: Result<T, E>) -> Option<T> {
        let i = slot as usize;
        if self.s.pref_revs[i] != 0 {
            return None;
        }
        res.map_err(|e| {
            eprintln!("{} preference could not be read: {e}", PREF_META[i].1);
            self.add_notice(PREF_META[i].2);
        })
        .ok()
    }

    fn apply_font(&mut self, font: TerminalFont, cx: &mut Context<Self>) {
        cx.set_global(font);
        for p in &self.projects {
            p.terminal
                .update(cx, |pane, cx| pane.apply_terminal_font(cx));
        }
    }

    fn apply_keymap(&mut self, keymap: Keymap, cx: &mut Context<Self>) {
        let (prev, next) = (Keymap::global(cx).clone(), keymap.clone());
        cx.set_global(keymap);
        shortcuts::rebind(cx, &prev, &next);
    }

    fn bump_pref(&mut self, slot: PrefSlot, w: &mut Window, cx: &mut Context<Self>) {
        let i = slot as usize;
        self.s.pref_revs[i] = self.s.pref_revs[i].wrapping_add(1);
        self.save_preferences(w, cx);
        cx.notify();
    }

    /// Write any dirty preference files in a single serialized background batch.
    fn save_preferences(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.s.pref_saving || self.s.pref_revs == self.s.pref_saved {
            return;
        }
        self.s.pref_saving = true;
        let revs = self.s.pref_revs;
        let dirty = |s: PrefSlot| self.s.pref_revs[s as usize] != self.s.pref_saved[s as usize];
        let app_v = dirty(PrefSlot::Appearance).then(theme::appearance);
        let typo_v = dirty(PrefSlot::Typography).then(|| TypographyConfig {
            terminal: TerminalFont::global(cx).clone(),
            agent: AgentFont::global(cx).clone(),
        });
        let shell_v = dirty(PrefSlot::Shell).then(|| TerminalShell::global(cx).clone());
        let km_v = dirty(PrefSlot::Keymap).then(|| Keymap::global(cx).clone());
        let root_v = dirty(PrefSlot::ProjectRoot).then(|| ProjectRoot::global(cx).clone());
        let inst_v =
            dirty(PrefSlot::AgentInstructions).then(|| AgentInstructions::global(cx).clone());
        let base = self.storage_path.clone();
        let work = move || -> [Option<io::Result<()>>; PREF_COUNT] {
            let f = |s: PrefSlot| base.with_file_name(PREF_META[s as usize].0);
            let config_dir = agent_instructions::config_dir_from_storage(&base);
            [
                app_v.map(|v| appearance::save(&f(PrefSlot::Appearance), v)),
                typo_v.map(|v| terminal_font::save_typography(&config_dir, &v)),
                shell_v.map(|v| terminal_shell::save(&f(PrefSlot::Shell), &v)),
                km_v.map(|v| keymap::save(&f(PrefSlot::Keymap), &v)),
                root_v.map(|v| project_root::save(&f(PrefSlot::ProjectRoot), &v)),
                inst_v.map(|v| agent_instructions::save(&config_dir, &v)),
            ]
        };
        Self::spawn_bg(w, cx, work, move |v, results, w, cx| {
            v.s.pref_saving = false;
            let mut err = [false; 2];
            for (i, res) in results.into_iter().enumerate() {
                let is_app = i == PrefSlot::Appearance as usize;
                match res {
                    Some(Ok(())) => {
                        v.s.pref_saved[i] = revs[i];
                        v.remove_notice(PREF_META[i].2);
                        if is_app {
                            v.remove_notice(APPEARANCE_SAVE_ERROR);
                        }
                    }
                    Some(Err(e)) => {
                        eprintln!("{} preference could not be saved: {e}", PREF_META[i].1);
                        err[usize::from(!is_app)] = true;
                    }
                    None => {}
                }
            }
            if err[0] {
                v.add_notice(APPEARANCE_SAVE_ERROR);
                v.s.close_after_save = None;
            }
            if err[1] {
                v.add_notice(PREFERENCES_SAVE_ERROR);
            } else {
                v.remove_notice(PREFERENCES_SAVE_ERROR);
            }
            if err == [false, false] {
                v.save_preferences(w, cx);
                if v.s.close_after_save.is_some() {
                    v.complete_window_close(w, cx);
                }
            }
            cx.notify();
        });
    }

    fn reload_agent_instructions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let slot = PrefSlot::AgentInstructions as usize;
        if self.s.pref_revs[slot] != self.s.pref_saved[slot] {
            return;
        }
        let rev = self.s.pref_revs[slot];
        let config_dir = agent_instructions::config_dir_from_storage(&self.storage_path);
        Self::spawn_bg(
            w,
            cx,
            move || agent_instructions::load(&config_dir),
            move |v, res, w, cx| {
                if v.s.pref_revs[slot] != rev {
                    return;
                }
                if let Ok(loaded) = res {
                    cx.set_global(loaded);
                    if let Some((panel, _)) = &v.settings {
                        panel.update(cx, |p, cx| p.sync_instructions_from_global(w, cx));
                    }
                    cx.notify();
                }
            },
        );
    }

    fn open_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_on(SettingsTab::Appearance, false, w, cx);
    }

    fn open_settings_on(
        &mut self,
        tab: SettingsTab,
        resume_create: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_available() || self.s.picker_pending || self.s.pending_close.is_some() {
            return;
        }
        self.s.selector_open = false;
        self.s.resume_create_after_settings = resume_create;
        self.s.project_root_updated_in_settings = false;
        let active_project = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.projects.get(ws.active))
            .map(|p| p.path.clone());
        let config_dir = agent_instructions::config_dir_from_storage(&self.storage_path);
        let panel = cx.new(|cx| SettingsPanel::new(tab, active_project, config_dir, w, cx));
        let sub = cx.subscribe_in(&panel, w, |v, _, e, w, cx| v.on_settings_event(e, w, cx));
        let focus = panel.read(cx).initial_focus().clone();
        self.settings = Some((panel, sub));
        self.reload_agent_instructions(w, cx);
        w.focus(&focus);
        cx.notify();
    }

    fn on_settings_event(&mut self, e: &SettingsEvent, w: &mut Window, cx: &mut Context<Self>) {
        match e {
            SettingsEvent::AppearanceChanged(a) if !self.is_scheduling() => {
                theme::set_appearance(*a);
                FileEditor::apply_appearance(cx);
                for p in &self.projects {
                    p.terminal.update(cx, |pane, cx| pane.apply_appearance(cx));
                    p.files.update(cx, |_, cx| cx.notify());
                    p.git.update(cx, |_, cx| cx.notify());
                }
                self.bump_pref(PrefSlot::Appearance, w, cx);
                if self.settings.is_none() {
                    self.focus_active(w, cx);
                }
            }
            SettingsEvent::AgentFontChanged(font) => {
                cx.set_global(AgentFont(font.clone()));
                cx.refresh_windows();
                self.bump_pref(PrefSlot::Typography, w, cx);
            }
            SettingsEvent::FontChanged(font) => {
                self.apply_font(font.clone(), cx);
                self.bump_pref(PrefSlot::Typography, w, cx);
            }
            SettingsEvent::InstructionsChanged(instructions) => {
                cx.set_global(instructions.clone());
                self.bump_pref(PrefSlot::AgentInstructions, w, cx);
            }
            SettingsEvent::OpenInstructionFile(path) => {
                let target = path.clone();
                let current_text = {
                    let config_dir =
                        agent_instructions::config_dir_from_storage(&self.storage_path);
                    let instructions = AgentInstructions::global(cx);
                    if paths::same_path(&target, &agent_instructions::global_file_path(&config_dir))
                    {
                        instructions.global_text.clone()
                    } else if let Some(proj) = self
                        .workspace
                        .as_ref()
                        .and_then(|ws| ws.projects.get(ws.active))
                    {
                        instructions.project_text(&proj.path).to_owned()
                    } else {
                        String::new()
                    }
                };
                self.settings = None;
                self.s.resume_create_after_settings = false;
                self.s.project_root_updated_in_settings = false;
                Self::spawn_bg(
                    w,
                    cx,
                    move || {
                        agent_instructions::ensure_file_exists(&target, &current_text)
                            .map(|()| target)
                    },
                    move |v, res, w, cx| {
                        match res {
                            Ok(file) => {
                                if let Some(idx) = v.workspace.as_ref().map(|ws| ws.active)
                                    && let Some(proj) = v.projects.get(idx)
                                {
                                    proj.terminal
                                        .update(cx, |term, cx| term.open_file(file, w, cx));
                                }
                            }
                            Err(err) => {
                                eprintln!("Could not open Zeod AGENTS.md file: {err}");
                                v.add_notice("Could not open the Zeod AGENTS.md file.");
                            }
                        }
                        cx.notify();
                    },
                );
                cx.notify();
            }
            SettingsEvent::ShellChanged(shell) => {
                cx.set_global(shell.clone());
                self.bump_pref(PrefSlot::Shell, w, cx);
            }
            SettingsEvent::ProjectRootChanged(root) => {
                self.s.project_root_updated_in_settings = root.directory.is_some();
                cx.set_global(root.clone());
                self.bump_pref(PrefSlot::ProjectRoot, w, cx);
            }
            SettingsEvent::Closed if self.settings.take().is_some() => {
                let resume = std::mem::take(&mut self.s.resume_create_after_settings);
                let updated = std::mem::take(&mut self.s.project_root_updated_in_settings);
                if resume
                    && updated
                    && let Some(root) = ProjectRoot::global(cx).directory.clone()
                {
                    self.open_create_project_dialog(root, w, cx);
                } else {
                    self.focus_active(w, cx);
                    cx.notify();
                }
            }
            SettingsEvent::ShortcutChanged(..)
            | SettingsEvent::ShortcutReset(_)
            | SettingsEvent::AllShortcutsReset => {
                let mut km = Keymap::global(cx).clone();
                let ok = match e {
                    SettingsEvent::ShortcutChanged(s, ks) => km.assign(*s, ks).is_ok(),
                    SettingsEvent::ShortcutReset(s) => {
                        km.reset(*s);
                        true
                    }
                    SettingsEvent::AllShortcutsReset => {
                        km.reset_all();
                        true
                    }
                    _ => false,
                };
                if ok {
                    self.apply_keymap(km, cx);
                    self.bump_pref(PrefSlot::Keymap, w, cx);
                }
            }
            SettingsEvent::AppearanceChanged(_) | SettingsEvent::Closed => {}
        }
    }

    fn push_terminal(
        &mut self,
        path: PathBuf,
        count: usize,
        active: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (grid, tab_titles) = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.projects.iter().find(|p| p.path == path))
            .map(|p| (p.grid.clone(), p.tab_titles.clone()))
            .unwrap_or_default();
        let terminal = cx.new(|cx| {
            let mut t = TerminalView::new(path.clone(), cx);
            t.restore_layout(count, active, cx);
            t.restore_tab_titles(&tab_titles, cx);
            t.restore_grid(grid, cx);
            t
        });
        let proj_path = path.clone();
        let term_sub = cx.subscribe_in(&terminal, w, move |v, term, ev, w, cx| match ev {
            TerminalPanelEvent::Review { file, action } => {
                if let Some(p) = v.project_for(term.entity_id()) {
                    p.git
                        .update(cx, |g, cx| g.dispatch_review(file, action, w, cx));
                }
            }
            TerminalPanelEvent::FilesSaved => {
                if let Some(p) = v.project_for(term.entity_id()) {
                    p.git.update(cx, |g, cx| g.refresh(cx));
                }
                v.reload_agent_instructions(w, cx);
            }
            TerminalPanelEvent::ContentChanged => {
                v.on_content_changed(w, cx);
                cx.notify();
            }
            TerminalPanelEvent::LayoutChanged | TerminalPanelEvent::CloseRequested => {
                if matches!(ev, TerminalPanelEvent::CloseRequested) {
                    term.update(cx, |t, cx| t.activate(cx));
                }
                let (c, a, titles, grid) = {
                    let t = term.read(cx);
                    let (c, a) = t.layout_snapshot();
                    (c, a, t.tab_titles_snapshot(cx), t.grid_snapshot())
                };
                if let Some(ws) = &mut v.workspace
                    && let Some(p) = ws.projects.iter_mut().find(|p| p.path == path)
                {
                    p.update_layout(c, a);
                    p.update_tab_titles(titles);
                    p.grid = grid;
                }
                v.on_content_changed(w, cx);
                v.persist(w, cx);
                cx.notify();
            }
        });
        let files = cx.new(|cx| FilesPanel::new(proj_path.clone(), terminal.downgrade(), w, cx));
        let git = cx.new(|cx| GitPanel::new(proj_path.clone(), terminal.downgrade(), w, cx));
        let (fp, gp) = (terminal.clone(), terminal.clone());
        let file_sub = cx.subscribe_in(&files, w, move |v, _, e, w, cx| {
            v.open_panel_item(&fp, e, w, cx);
        });
        let git_sub = cx.subscribe_in(&git, w, move |v, _, e, w, cx| {
            v.open_panel_item(&gp, e, w, cx);
        });
        let obs_files = files.clone();
        let obs_term = terminal.clone();
        let (mut last_rev, mut last_sync) = (0u64, None);
        let git_obs = cx.observe(&git, move |_, git, cx| {
            let (rev, sync, status, branch) = {
                let g = git.read(cx);
                let r = g.status_revision();
                (
                    r,
                    g.sync_counts(),
                    (r != last_rev).then(|| g.status().cloned()),
                    g.branch().map(|b| SharedString::from(b.to_owned())),
                )
            };
            if let Some(status) = status {
                (last_rev, last_sync) = (rev, sync);
                obs_term.update(cx, |t, cx| t.set_git_branch(branch, cx));
                obs_files.update(cx, |f, cx| match status {
                    Some(s) => f.set_git_status(&s, cx),
                    None => f.clear_git_status(cx),
                });
                cx.notify();
            } else if sync != last_sync {
                last_sync = sync;
                cx.notify();
            }
        });
        let (tid, kp) = (terminal.entity_id(), proj_path.clone());
        Self::spawn_bg(
            w,
            cx,
            move || project_files::project_kind(&kp),
            move |v, k, _, cx| {
                if let Some(p) = v
                    .projects
                    .iter_mut()
                    .find(|p| p.terminal.entity_id() == tid)
                {
                    p.project_kind = k;
                    cx.notify();
                }
            },
        );
        let path_str = proj_path.to_string_lossy().into_owned();
        let path_lower = path_str.to_lowercase();
        self.projects.push(ProjectTerminals {
            name: project_name(&proj_path).into(),
            path_display: path_str.into(),
            path_lower,
            terminal,
            files,
            git,
            sidebar_tab: SidebarTab::Files,
            project_kind: None,
            _subscriptions: [term_sub, file_sub, git_sub, git_obs],
        });
    }

    fn focus_active(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.active_project() {
            p.terminal.update(cx, |t, cx| t.focus(w, cx));
            if p.sidebar_tab == SidebarTab::Files {
                p.files.update(cx, |f, cx| f.activate(cx));
            }
            p.git.update(cx, |g, cx| g.activate(cx));
            w.set_window_title(&format!("{} — Zeod", p.name));
        }
    }

    fn capture_window_bounds(w: &Window, prev: Option<SavedWindow>) -> Option<SavedWindow> {
        let valid = |b: Bounds<Pixels>, mode| {
            let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
            (bw >= window_state::MIN_WINDOW_WIDTH && bh >= window_state::MIN_WINDOW_HEIGHT).then(
                || SavedWindow::new(f32::from(b.origin.x), f32::from(b.origin.y), bw, bh, mode),
            )
        };
        match w.window_bounds() {
            WindowBounds::Windowed(b) => valid(b, WindowMode::Windowed).or(prev),
            WindowBounds::Maximized(b) => valid(b, WindowMode::Maximized).or_else(|| {
                prev.map(|p| SavedWindow {
                    rect: p.rect,
                    mode: WindowMode::Maximized,
                })
            }),
            WindowBounds::Fullscreen(_) => prev,
        }
    }

    fn resize(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let next = Self::capture_window_bounds(w, self.s.window_bounds);
        if next != self.s.window_bounds {
            self.s.window_bounds = next;
            if let (false, Some(saved)) = (self.storage_path.as_os_str().is_empty(), next) {
                let path = self.storage_path.with_file_name("window-state.json");
                self.s._window_save_task = Some(cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(350))
                        .await;
                    let _ = cx
                        .background_executor()
                        .spawn(async move { window_state::save(&path, saved) })
                        .await;
                }));
            }
        }
        cx.notify();
    }

    fn select_project(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let prev = ws.active;
        if !ws.select_project(index) {
            return;
        }
        self.s.selector_open = false;
        self.project_tabs_scroll.scroll_to_item(index);
        self.project_list_scroll.scroll_to_item(index);
        self.focus_active(w, cx);
        if prev != index
            && let Some(p) = self.active_project()
            && p.git.read(cx).status().is_some()
        {
            p.git.update(cx, |g, cx| g.refresh(cx));
        }
        self.persist(w, cx);
        cx.notify();
    }

    fn cycle_project(&mut self, reverse: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = &self.workspace
            && ws.projects.len() > 1
        {
            let n = ws.projects.len();
            self.select_project((ws.active + if reverse { n - 1 } else { 1 }) % n, w, cx);
        }
    }

    fn filtered_project_indices(&self) -> Vec<usize> {
        let Some(ws) = &self.workspace else {
            return Vec::new();
        };
        ws.projects
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                self.projects.get(*i).is_some_and(|live| {
                    self.s.project_query.is_empty()
                        || live.path_lower.contains(&self.s.project_query)
                })
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn clear_project_filter(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.s.project_query.is_empty() || !self.project_filter.read(cx).value().is_empty() {
            self.s.project_query.clear();
            self.project_filter
                .update(cx, |i, cx| i.set_value("", w, cx));
            cx.notify();
        }
    }

    fn step_filtered_project(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let visible = self.filtered_project_indices();
        if visible.is_empty() {
            return;
        }
        let active = self.workspace.as_ref().map(|ws| ws.active);
        let cur_pos = active.and_then(|a| visible.iter().position(|&i| i == a));
        let next_pos = match key {
            "down" => cur_pos.map_or(0, |p| (p + 1) % visible.len()),
            "up" => cur_pos.map_or(visible.len() - 1, |p| {
                (p + visible.len() - 1) % visible.len()
            }),
            "home" => 0,
            "end" => visible.len() - 1,
            _ => return,
        };
        let target = visible[next_pos];
        self.select_project(target, w, cx);
        if let Some(p) = self.projects.get_mut(target) {
            p.sidebar_tab = SidebarTab::Projects;
        }
        self.project_list_scroll.scroll_to_item(next_pos);
        self.focus_sidebar(w, cx);
    }

    fn on_project_filter_key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "escape" => {
                self.clear_project_filter(w, cx);
                w.focus(&self.sidebar_focus);
                cx.stop_propagation();
            }
            "down" => {
                let visible = self.filtered_project_indices();
                if let Some(&first) = visible.first() {
                    let active = self.workspace.as_ref().map(|ws| ws.active);
                    if active.is_none_or(|a| !visible.contains(&a)) {
                        self.select_project(first, w, cx);
                        if let Some(p) = self.projects.get_mut(first) {
                            p.sidebar_tab = SidebarTab::Projects;
                        }
                        self.project_list_scroll.scroll_to_item(0);
                    }
                    w.focus(&self.sidebar_focus);
                    cx.stop_propagation();
                }
            }
            "enter" => {
                let visible = self.filtered_project_indices();
                if let Some(&first) = visible.first() {
                    let active = self.workspace.as_ref().map(|ws| ws.active);
                    if active.is_none_or(|a| !visible.contains(&a)) {
                        self.select_project(first, w, cx);
                    } else {
                        self.focus_active(w, cx);
                    }
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    fn toggle_selector(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.s.selector_open = !self.s.selector_open;
        self.s.selector_selected = self.workspace.as_ref().map_or(0, |ws| ws.active);
        if self.s.selector_open {
            self.selector_scroll
                .scroll_to_item(self.s.selector_selected);
            w.focus(&self.selector_focus);
        } else {
            w.focus(&self.selector_trigger_focus);
        }
        cx.notify();
    }

    fn open_project_path(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = &mut self.workspace {
            let before = ws.projects.len();
            let i = ws.insert_project(path);
            let path = ws.projects[i].path.clone();
            if ws.projects.len() > before {
                self.push_terminal(path, 1, 0, w, cx);
            }
            self.project_tabs_scroll.scroll_to_item(i);
            self.project_list_scroll.scroll_to_item(i);
            self.resize(w, cx);
            self.focus_active(w, cx);
            self.persist(w, cx);
        }
    }

    fn start_create_project(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.is_available() || self.s.picker_pending || self.s.pending_close.is_some() {
            return;
        }
        self.s.selector_open = false;
        match ProjectRoot::global(cx).directory.clone() {
            Some(root) => self.open_create_project_dialog(root, w, cx),
            None => {
                self.prompt_choice_with_level(
                    PromptLevel::Info,
                    "Choose a default projects folder",
                    "New projects are created as empty folders inside your default projects folder. Open Settings to select one?",
                    &["Cancel", "Open Settings"],
                    w,
                    cx,
                    |v, choice, w, cx| {
                        if choice == 1 {
                            v.open_settings_on(SettingsTab::Workspace, true, w, cx);
                        } else {
                            v.focus_active(w, cx);
                        }
                    },
                );
            }
        }
    }

    fn open_create_project_dialog(
        &mut self,
        root: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_none() || self.is_scheduling() || self.s.close_after_save.is_some() {
            return;
        }
        self.s.selector_open = false;
        let dialog = cx.new(|cx| CreateProjectDialog::new(root, w, cx));
        let sub = cx.subscribe_in(&dialog, w, |v, _, e, w, cx| {
            v.on_create_project_event(e, w, cx)
        });
        self.create_project = Some((dialog, sub));
        cx.notify();
    }

    fn on_create_project_event(
        &mut self,
        e: &CreateProjectEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match e {
            CreateProjectEvent::Created(path) if self.create_project.take().is_some() => {
                self.open_project_path(path.clone(), w, cx);
                cx.notify();
            }
            CreateProjectEvent::OpenSettings if self.create_project.take().is_some() => {
                self.open_settings_on(SettingsTab::Workspace, true, w, cx);
            }
            CreateProjectEvent::Closed if self.create_project.take().is_some() => {
                self.focus_active(w, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    fn choose_project(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.is_available() || self.s.picker_pending {
            return;
        }
        self.s.picker_pending = true;
        self.s.selector_open = false;
        let bg = cx.background_executor().clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add project".into()),
        });
        let fut = async move {
            match picker.await {
                Ok(Ok(Some(paths))) => {
                    bg.spawn(async move {
                        let Some(p) = paths.into_iter().next() else {
                            return Ok(None);
                        };
                        let p = std::fs::canonicalize(p).map_err(|_| ())?;
                        p.is_dir()
                            .then(|| paths::without_windows_verbatim_prefix(&p))
                            .ok_or(())
                            .map(Some)
                    })
                    .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(()),
            }
        };
        Self::spawn_ui(w, cx, fut, |v, res, w, cx| {
            v.s.picker_pending = false;
            match res {
                Ok(Some(path)) => v.open_project_path(path, w, cx),
                Ok(None) => v.focus_active(w, cx),
                Err(()) => {
                    v.s.notice = Some(
                        "The folder could not be opened. Choose an accessible project folder."
                            .into(),
                    );
                }
            }
            cx.notify();
        })
        .detach();
        cx.notify();
    }

    fn prompt_choice_with_level(
        &mut self,
        level: PromptLevel,
        title: &str,
        detail: &str,
        buttons: &[&str],
        w: &mut Window,
        cx: &mut Context<Self>,
        on_result: impl FnOnce(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.s.prompt_pending = true;
        let prompt = w.prompt(level, title, Some(detail), buttons, cx);
        Self::spawn_ui(w, cx, prompt, move |v, ans, w, cx| {
            v.s.prompt_pending = false;
            on_result(v, ans.unwrap_or(0), w, cx);
            cx.notify();
        })
        .detach();
    }

    fn prompt_choice(
        &mut self,
        title: &str,
        detail: &str,
        buttons: &[&str],
        w: &mut Window,
        cx: &mut Context<Self>,
        on_result: impl FnOnce(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.prompt_choice_with_level(
            PromptLevel::Warning,
            title,
            detail,
            buttons,
            w,
            cx,
            on_result,
        );
    }

    fn prompt_confirm(
        &mut self,
        title: &str,
        detail: &str,
        buttons: [&str; 2],
        w: &mut Window,
        cx: &mut Context<Self>,
        on_accept: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.prompt_choice(title, detail, &buttons, w, cx, move |v, choice, w, cx| {
            if choice == 1 {
                on_accept(v, w, cx);
            } else {
                v.s.discard_on_close = false;
            }
        });
    }

    fn remove_project_by_path(&mut self, path: &Path, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = &mut self.workspace
            && let Some(i) = ws.projects.iter().position(|p| p.path == path)
            && ws.remove_project(i)
        {
            self.projects.remove(i);
            self.focus_active(w, cx);
            self.persist(w, cx);
        }
    }

    fn remove_project(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() || self.s.prompt_pending {
            return;
        }
        let Some(ws) = &self.workspace else { return };
        if ws.projects.len() <= 1 {
            return;
        }
        let path = ws.projects[index].path.clone();
        let t = self.projects[index].terminal.read(cx);
        if t.has_dirty_files(cx) || t.has_saving_files(cx) {
            return self.confirm_dirty_close(PendingClose::Project(path), w, cx);
        }
        let title = format!("Remove {}?", self.projects[index].name);
        let detail = format!(
            "Its {} will close. Files on disk stay in place.",
            count_label(t.terminal_count(), "terminal")
        );
        self.prompt_confirm(
            &title,
            &detail,
            ["Keep project", "Remove project"],
            w,
            cx,
            move |v, w, cx| v.remove_project_by_path(&path, w, cx),
        );
    }

    fn persist(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.s.revision += 1;
        if self.s.restore_warning.is_some() {
            return;
        }
        if self.s.close_after_save.is_some() {
            self.start_save(w, cx);
        } else if !self.s.saving {
            let target = self.s.revision;
            let timer = cx.background_executor().timer(Duration::from_millis(200));
            self.s._save_debounce = Some(Self::spawn_ui(w, cx, timer, move |v, (), w, cx| {
                if v.s.revision == target && v.s.saved_revision != target {
                    v.start_save(w, cx);
                }
            }));
        }
    }

    fn start_save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (false, false, Some(ws)) = (
            self.s.saving,
            self.s.restore_warning.is_some(),
            self.workspace.clone(),
        ) else {
            return;
        };
        self.s._save_debounce = None;
        self.s.saving = true;
        self.s.save_failed = false;
        let (rev, path) = (self.s.revision, self.storage_path.clone());
        let win_st = self
            .s
            .close_after_save
            .is_some()
            .then(|| Self::capture_window_bounds(w, self.s.window_bounds))
            .flatten()
            .filter(|_| !path.as_os_str().is_empty());
        let work = move || {
            if let Some(st) = win_st {
                let _ = window_state::save(&path.with_file_name("window-state.json"), st);
            }
            ws.save_owned(&path)
        };
        Self::spawn_bg(w, cx, work, move |v, res, w, cx| {
            v.s.saving = false;
            match res {
                Ok(()) => {
                    v.s.save_failed = false;
                    v.s.saved_revision = rev;
                    if v.s.revision != rev {
                        v.start_save(w, cx);
                    } else if v.s.close_after_save.is_some() {
                        v.complete_window_close(w, cx);
                    }
                }
                Err(e) => {
                    eprintln!("Terminal layout save failed: {e}");
                    v.s.save_failed = true;
                    v.s.close_after_save = None;
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.workspace.is_none() {
            return !self.is_scheduling();
        }
        let modal_busy = self
            .settings
            .as_ref()
            .is_some_and(|(s, _)| s.read(cx).picker_pending())
            || self
                .create_project
                .as_ref()
                .is_some_and(|(d, _)| d.read(cx).is_creating());
        if self.is_scheduling()
            || modal_busy
            || self.s.prompt_pending
            || self.s.picker_pending
            || self.s.close_after_save.is_some()
            || self.s.pending_close.is_some()
        {
            return false;
        }
        self.s.discard_on_close = false;
        if self.has_unsaved_files(cx) {
            self.confirm_dirty_close(PendingClose::Window, window, cx);
        } else if self.layout_blocked() {
            self.prompt_confirm(
                "Close without saving this layout?",
                "Running shells and commands will stop. The previous saved layout will be kept.",
                ["Cancel", "Close without saving"],
                window,
                cx,
                |_, w, _| w.remove_window(),
            );
        } else if !self.has_running_sessions(cx) {
            self.close_after_persist(CloseMode::Window, window, cx);
        } else {
            self.prompt_confirm(
                "Close all terminals?",
                "Running shells and commands will stop. Your project folders and terminal layout will be saved.",
                ["Cancel", "Close terminals"],
                window,
                cx,
                |v, w, cx| v.close_after_persist(CloseMode::Window, w, cx),
            );
        }
        false
    }

    fn replace_saved_layout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.s.prompt_pending || self.s.picker_pending || self.s.restore_warning.is_none() {
            return;
        }
        self.prompt_confirm(
            "Replace the saved layout?",
            "The saved layout could not be restored. Replace it with the projects and terminal tabs currently open?",
            ["Cancel", "Replace saved layout"],
            w,
            cx,
            |v, w, cx| {
                v.s.restore_warning = None;
                v.persist(w, cx);
            },
        );
    }

    fn toggle_sidebar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.interaction_locked()
            && let Some(ws) = &mut self.workspace
        {
            ws.sidebar_visible = !ws.sidebar_visible;
            self.resize(w, cx);
            self.focus_active(w, cx);
            self.persist(w, cx);
        }
    }

    fn show_sidebar(&mut self, tab: Option<SidebarTab>, w: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        if let Some(ws) = &mut self.workspace {
            if !ws.sidebar_visible {
                ws.sidebar_visible = true;
                self.resize(w, cx);
                self.persist(w, cx);
            }
            match tab {
                Some(t) => self.select_sidebar(t, w, cx),
                None => self.focus_sidebar(w, cx),
            }
        }
    }

    fn open_panel_item(
        &mut self,
        pane: &Entity<TerminalView>,
        event: &ProjectPanelEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.interaction_locked() {
            return;
        }
        match event {
            ProjectPanelEvent::ToggleSidebar => return self.toggle_sidebar(w, cx),
            ProjectPanelEvent::FilesChanged => {
                if let Some(p) = self.project_for(pane.entity_id()) {
                    p.git.update(cx, |g, cx| g.refresh(cx));
                }
                return;
            }
            ProjectPanelEvent::BranchChanged | ProjectPanelEvent::WorktreeChanged => {
                if let Some(p) = self.project_for(pane.entity_id()) {
                    p.files.update(cx, |f, cx| f.refresh(cx));
                    pane.update(cx, |pane, cx| pane.reload_clean_files(w, cx));
                }
                return;
            }
            ProjectPanelEvent::OpenFile(_) | ProjectPanelEvent::OpenDiff { .. } => {}
        }
        let is_active = self
            .active_project()
            .is_some_and(|p| p.terminal.entity_id() == pane.entity_id());
        let focus = w.focused(cx);
        pane.update(cx, |pane, cx| match event {
            ProjectPanelEvent::OpenFile(path) => pane.open_file(path.clone(), w, cx),
            ProjectPanelEvent::OpenDiff {
                file,
                content,
                activate,
            } => {
                pane.open_diff(file.clone(), content.clone(), *activate, w, cx);
            }
            _ => {}
        });
        if (!is_active
            || matches!(event, ProjectPanelEvent::OpenDiff { file, .. } if file.commit.is_some()))
            && let Some(focus) = focus
        {
            w.focus(&focus);
        }
    }

    fn focus_sidebar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.active_project() else {
            return;
        };
        match p.sidebar_tab {
            SidebarTab::Files => p.files.update(cx, |f, cx| f.focus(w, cx)),
            SidebarTab::Git => p.git.update(cx, |g, cx| g.focus(w, cx)),
            SidebarTab::Projects => w.focus(&self.sidebar_focus),
        }
    }

    fn select_sidebar(&mut self, tab: SidebarTab, w: &mut Window, cx: &mut Context<Self>) {
        if tab != SidebarTab::Projects {
            self.clear_project_filter(w, cx);
        }
        if let Some(ws) = &self.workspace
            && let Some(p) = self.projects.get_mut(ws.active)
        {
            p.sidebar_tab = tab;
        }
        self.focus_sidebar(w, cx);
        if tab == SidebarTab::Git
            && let Some(p) = self.active_project()
        {
            p.git.update(cx, |g, cx| g.refresh(cx));
        }
        cx.notify();
    }

    fn project_info(
        &self,
        index: usize,
        path: &Path,
        cx: &App,
    ) -> (
        SharedString,
        SharedString,
        Option<SharedString>,
        Option<usize>,
        TerminalSummary,
    ) {
        match self.projects.get(index) {
            Some(p) => {
                let g = p.git.read(cx);
                (
                    p.name.clone(),
                    p.path_display.clone(),
                    g.branch().map(|b| SharedString::from(b.to_owned())),
                    g.change_count().filter(|&c| c > 0),
                    p.terminal.read(cx).terminal_summary(cx),
                )
            }
            None => (
                project_name(path).into(),
                path.to_string_lossy().into_owned().into(),
                None,
                None,
                TerminalSummary::default(),
            ),
        }
    }

    fn confirm_dirty_close(
        &mut self,
        intent: PendingClose,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.s.prompt_pending || self.s.pending_close.is_some() {
            return;
        }
        let detail = if matches!(intent, PendingClose::Project(_)) {
            "Removing this project also stops its terminals. Save changed files, discard their edits, or cancel."
        } else {
            "Closing also stops the affected terminals. Save all changed files, discard their edits, or cancel."
        };
        let btns = ["Cancel", "Save all and close", "Discard changes and close"];
        self.prompt_choice(
            "Save changed files before closing?",
            detail,
            &btns,
            w,
            cx,
            move |v, ans, w, cx| {
                if ans == 1 || ans == 2 {
                    v.s.discard_on_close = ans == 2;
                    v.s.pending_close = Some(intent.clone());
                    if ans == 1 {
                        for pane in v.close_panes(&intent) {
                            pane.update(cx, |p, cx| p.save_all(w, cx));
                        }
                    }
                    v.continue_pending_close(w, cx);
                }
            },
        );
    }

    fn close_panes(&self, intent: &PendingClose) -> Vec<Entity<TerminalView>> {
        match intent {
            PendingClose::Window | PendingClose::UpdateRestart => {
                self.projects.iter().map(|p| p.terminal.clone()).collect()
            }
            PendingClose::Project(path) => self
                .workspace
                .as_ref()
                .and_then(|ws| ws.projects.iter().position(|p| &p.path == path))
                .and_then(|i| self.projects.get(i))
                .map(|p| vec![p.terminal.clone()])
                .unwrap_or_default(),
        }
    }

    fn on_content_changed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.s.close_after_save.take().is_some() {
            self.s.discard_on_close = false;
            self.s.notice =
                Some("Files changed while closing. Review the changes and close again.".into());
        }
        self.continue_pending_close(w, cx);
    }

    fn complete_window_close(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(mode) = self.s.close_after_save else {
            return;
        };
        if self.is_scheduling()
            || self.s.saving
            || self.s.revision != self.s.saved_revision
            || self.s.pref_saving
            || self.s.pref_revs != self.s.pref_saved
        {
            return;
        }
        if !self.s.discard_on_close && self.has_unsaved_files(cx) {
            self.s.close_after_save = None;
            self.s.notice = Some(
                "Files changed while closing. Save them or close again to review the changes."
                    .into(),
            );
            return cx.notify();
        }
        match mode {
            CloseMode::Update => self.schedule_prepared_update(w, cx),
            CloseMode::Window => w.remove_window(),
        }
    }

    fn continue_pending_close(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(intent) = self.s.pending_close.clone() else {
            return;
        };
        let panes = self.close_panes(&intent);
        if panes.iter().any(|p| p.read(cx).has_saving_files(cx)) {
            return;
        }
        self.s.pending_close = None;
        if !self.s.discard_on_close
            && let Some(pane) = panes
                .iter()
                .find(|p| p.read(cx).has_dirty_files(cx))
                .cloned()
        {
            if let Some(i) = self
                .projects
                .iter()
                .position(|p| p.terminal.entity_id() == pane.entity_id())
            {
                self.select_project(i, w, cx);
            }
            self.s.notice =
                Some("Some files could not be saved. Resolve their errors before closing.".into());
            return pane.update(cx, |p, cx| p.focus_dirty_file(w, cx));
        }
        self.finish_close_intent(intent, w, cx);
    }

    fn finish_close_intent(
        &mut self,
        intent: PendingClose,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match intent {
            PendingClose::Window if self.layout_blocked() => w.remove_window(),
            PendingClose::Window => self.close_after_persist(CloseMode::Window, w, cx),
            PendingClose::Project(path) => {
                self.s.discard_on_close = false;
                self.remove_project_by_path(&path, w, cx);
            }
            PendingClose::UpdateRestart if self.layout_blocked() => {
                self.s.notice = Some(UPDATE_LAYOUT_ERROR.into());
                self.s.discard_on_close = false;
            }
            PendingClose::UpdateRestart if !self.has_running_sessions(cx) => {
                self.close_after_persist(CloseMode::Update, w, cx);
            }
            PendingClose::UpdateRestart => {
                self.prompt_confirm(
                    "Restart Zeod to install the update?",
                    "Running shells and commands will stop after the latest workspace layout is saved.",
                    ["Cancel", "Restart to update"],
                    w,
                    cx,
                    |v, w, cx| v.close_after_persist(CloseMode::Update, w, cx),
                );
            }
        }
    }

    fn finish_sidebar_drag(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.s.resizing_sidebar {
            self.s.resizing_sidebar = false;
            self.persist(w, cx);
            cx.notify();
        }
    }

    fn on_sidebar_drag(&mut self, e: &MouseMoveEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.s.resizing_sidebar {
            return;
        }
        if e.pressed_button != Some(MouseButton::Left) {
            return self.finish_sidebar_drag(w, cx);
        }
        let clamped =
            Some(f32::from(e.position.x).clamp(chrome::SIDEBAR_MIN, chrome::SIDEBAR_MAX) as u16);
        if let Some(ws) = &mut self.workspace
            && ws.sidebar_width != clamped
        {
            ws.sidebar_width = clamped;
            cx.notify();
        }
    }

    fn on_root_key_down(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        // Return without stopping propagation so modal text inputs still receive platform text input.
        if self.interaction_locked() {
            return;
        }
        if e.keystroke.key == "escape" && self.s.selector_open {
            self.s.selector_open = false;
            w.focus(&self.selector_trigger_focus);
            cx.stop_propagation();
            return cx.notify();
        }
        let m = e.keystroke.modifiers;
        if !m.control && !m.alt && !m.platform {
            if e.keystroke.key == "tab" {
                if m.shift {
                    w.focus_prev();
                } else {
                    w.focus_next();
                }
                cx.stop_propagation();
            } else if e.keystroke.key == "f6" && m.shift {
                w.focus_prev();
                cx.stop_propagation();
            }
        }
    }

    fn project_strip(&self, available: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (projects, active_i) = self
            .workspace
            .as_ref()
            .map_or((&[][..], 0), |w| (w.projects.as_slice(), w.active));
        let can_remove = available && !self.s.picker_pending && projects.len() > 1;
        let owner = cx.entity();
        let tabs = projects.iter().enumerate().map(|(i, proj)| {
            let active = i == active_i;
            let (name, path_disp, branch, changes, summary) = self.project_info(i, &proj.path, cx);
            let badge_c = if active { theme::focus() } else { theme::ash() };
            let menu = project_menu_builder(&owner, i, &proj.path, can_remove);
            let label = if available {
                hover_label("project-tab", name).truncate()
            } else {
                div().min_w_0().truncate().child(name)
            };
            let tab = underline_tab(("project-tab", i), "project-tab", active, available)
                .debug_selector(move || format!("project-tab-{i}"))
                .max_w(px(chrome::PROJECT_TAB_MAX_WIDTH))
                .px(px(10.0))
                .gap(px(chrome::SMALL_GAP))
                .text_size(px(chrome::TITLEBAR_TEXT_SIZE))
                .tooltip(lazy_tooltip(move || {
                    project_tooltip(
                        &path_disp,
                        branch.as_ref().map(|b| b.as_ref()),
                        changes,
                        summary,
                    )
                }))
                .on_click_if(
                    available,
                    cx.listener(move |v, _, w, cx| {
                        if active {
                            v.focus_active(w, cx)
                        } else {
                            v.select_project(i, w, cx)
                        }
                    }),
                )
                .child(label)
                .children(project_signal_badges(changes, badge_c, summary));
            div()
                .id(("project-tab-wrap", i))
                .h_full()
                .flex_shrink_0()
                .child(tab.context_menu(move |m, _, _| menu(m)))
        });
        let add_hint = Keymap::global(cx).hint(Shortcut::AddProject);
        let open = self.s.selector_open;
        let chevron = if open {
            "icons/chevron-up.svg"
        } else {
            "icons/chevron-down.svg"
        };
        let drag = div()
            .flex_1()
            .min_w(px(48.0))
            .h_full()
            .window_control_area(WindowControlArea::Drag);
        hstack()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                hstack()
                    .id("project-tabs")
                    .track_scroll(&self.project_tabs_scroll)
                    .flex_initial()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                div()
                    .relative()
                    .ml(px(4.0))
                    .flex_shrink_0()
                    .on_children_prepainted(cx.processor(|v, b: Vec<Bounds<Pixels>>, _, _| {
                        v.s.selector_bounds = b.first().copied();
                    }))
                    .child({
                        let btn = tb_icon_btn(
                            "project-selector",
                            chevron,
                            chrome::CONTROL_INSET,
                            available,
                        );
                        btn.debug_selector(|| "project-selector".into())
                            .track_focus(&self.selector_trigger_focus.clone().tab_stop(available))
                            .when(open, |b| {
                                b.bg(theme::selection()).border_color(theme::edge_hard())
                            })
                            .tooltip(lazy_tooltip(move || {
                                format!("Switch, create, or add project · {add_hint}").into()
                            }))
                            .on_click_if(available, Self::click(cx, Self::toggle_selector))
                    })
                    .when(open, |w| {
                        let popup = anchored().snap_to_window().child(self.project_selector(cx));
                        w.child(
                            div()
                                .absolute()
                                .top(px(chrome::TAB_LIST_BUTTON + chrome::MENU_GAP))
                                .left_0()
                                .child(deferred(popup).with_priority(1)),
                        )
                    }),
            )
            .child(drag)
    }

    fn titlebar(
        &self,
        sidebar_visible: bool,
        available: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let scheduling = self.is_scheduling();
        let settings_hint = Keymap::global(cx).hint(Shortcut::OpenSettings);
        let sidebar_hint = Keymap::global(cx).hint(Shortcut::ToggleProjects);
        let max_tip = if w.is_maximized() {
            "Restore window"
        } else {
            "Maximize window"
        };
        let sep = div()
            .w(px(1.0))
            .h(px(16.0))
            .mr(px(4.0))
            .flex_shrink_0()
            .bg(theme::edge());
        chrome_bar(chrome::TITLEBAR_HEIGHT, theme::chrome(), false)
            .child(
                hstack()
                    .flex_shrink_0()
                    .h_full()
                    .pl(px(chrome::TITLEBAR_INSET))
                    .pr(px(chrome::INSET))
                    .whitespace_nowrap()
                    .line_height(px(31.0))
                    .font_family(chrome::HEADING_FONT)
                    .text_size(px(chrome::WORDMARK_SIZE))
                    .text_color(theme::focus())
                    .child("Zeod."),
            )
            .when(!sidebar_visible && !scheduling, |bar| {
                bar.child(
                    tb_icon_btn(
                        "toggle-projects",
                        "icons/sidebar.svg",
                        chrome::ICON_SIZE,
                        available,
                    )
                    .mr(px(4.0))
                    .tooltip(lazy_tooltip(move || {
                        format!("Toggle project sidebar · {sidebar_hint}").into()
                    }))
                    .on_click_if(available, Self::click(cx, Self::toggle_sidebar)),
                )
            })
            .when(!scheduling, |bar| {
                bar.child(sep).child(self.project_strip(available, cx))
            })
            .when(scheduling, |bar| {
                bar.child(
                    div()
                        .flex_1()
                        .h_full()
                        .window_control_area(WindowControlArea::Drag),
                )
            })
            .child(
                window_control("open-settings", "icons/cog.svg", false, None)
                    .tooltip(lazy_tooltip(move || {
                        format!("Settings · {settings_hint}").into()
                    }))
                    .on_click(Self::click(cx, Self::open_settings)),
            )
            .child(
                window_control(
                    "window-minimize",
                    "icons/window-min.svg",
                    false,
                    Some(WindowControlArea::Min),
                )
                .tooltip(text_tooltip("Minimize window"))
                .on_click(|_, w, _| w.minimize_window()),
            )
            .child(
                window_control(
                    "window-maximize",
                    "icons/window-max.svg",
                    false,
                    Some(WindowControlArea::Max),
                )
                .tooltip(text_tooltip(max_tip))
                .on_click(|_, w, _| w.zoom_window()),
            )
            .child(
                window_control("window-close", "icons/window-close.svg", true, None)
                    .tooltip(text_tooltip("Close window"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        if v.request_close(w, cx) {
                            w.remove_window();
                        }
                    })),
            )
    }

    fn update_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let ver = app_update::CURRENT_VERSION;
        let (status, actionable, is_err): (SharedString, bool, bool) = match &self.s.update_state {
            UpdateState::Unavailable => (format!("Zeod {ver} · dev build").into(), false, false),
            UpdateState::Checking => ("Checking for updates…".into(), false, false),
            UpdateState::Current => (format!("Zeod {ver}").into(), false, false),
            UpdateState::Available(v) => (format!("Update {v} available").into(), true, false),
            UpdateState::Downloading => ("Preparing update…".into(), false, false),
            UpdateState::Prepared(v) => (format!("Update {v} ready").into(), true, false),
            UpdateState::Scheduling => ("Starting update…".into(), false, false),
            UpdateState::Error(_) => ("Update check failed".into(), true, true),
        };
        let (owner, state) = (cx.entity(), self.s.update_state.clone());
        let (tip_state, tip_status) = (state.clone(), status.clone());
        let tooltip = lazy_tooltip(move || match &tip_state {
            UpdateState::Current => "Zeod is up to date".into(),
            UpdateState::Available(_) => "Download, then restart to update".into(),
            UpdateState::Prepared(_) => "Restart to finish updating".into(),
            UpdateState::Error(d) => format!("{d}\nClick to check for updates again").into(),
            _ => tip_status.clone(),
        });
        hstack()
            .id("app-update-status")
            .min_w_0()
            .gap(px(12.0))
            .child(
                status_segment("update-message", actionable)
                    .min_w_0()
                    .tooltip(tooltip)
                    .when(actionable, |el| {
                        el.text_color(if is_err {
                            theme::error()
                        } else {
                            theme::focus()
                        })
                        .on_click(Self::click(cx, Self::activate_update_action))
                    })
                    .child(div().min_w_0().truncate().child(status)),
            )
            .child(
                div()
                    .id("status-menu-tip")
                    .tooltip(text_tooltip("Version and updates"))
                    .child(
                        overflow_btn("status-menu", 24.0).dropdown_menu(move |menu, _, _| {
                            let (label, enabled) = match state {
                                UpdateState::Available(_) => ("Update and restart", true),
                                UpdateState::Prepared(_) => ("Restart to update", true),
                                UpdateState::Current | UpdateState::Error(_) => {
                                    ("Check for updates", true)
                                }
                                UpdateState::Unavailable => {
                                    ("Updates are available in installed builds", false)
                                }
                                _ => ("Update in progress…", false),
                            };
                            let settings_item =
                                deferred_menu_item("Settings…", None, &owner, Self::open_settings);
                            let update_item = deferred_menu_item(
                                label,
                                None,
                                &owner,
                                Self::activate_update_action,
                            )
                            .disabled(!enabled);
                            menu.item(menu_item(format!("Zeod {ver}"), None).disabled(true))
                                .item(settings_item)
                                .item(update_item)
                        }),
                    ),
            )
            .into_any_element()
    }

    fn sidebar(
        &self,
        changed: Option<usize>,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        const TABS: [(SidebarTab, &str, &str); 3] = [
            (SidebarTab::Files, "Files", "icons/files.svg"),
            (SidebarTab::Projects, "Projects", "icons/folder.svg"),
            (SidebarTab::Git, "Git", "icons/branch.svg"),
        ];
        let tab = self
            .active_project()
            .map_or(SidebarTab::Projects, |p| p.sidebar_tab);
        let changed = changed.filter(|&c| c > 0);
        let content = match (tab, self.active_project()) {
            (SidebarTab::Files, Some(p)) => p.files.clone().into_any_element(),
            (SidebarTab::Git, Some(p)) => p.git.clone().into_any_element(),
            _ => self.projects_panel(w, cx).into_any_element(),
        };
        vstack()
            .w(px(self.sidebar_width))
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .flex_shrink_0()
            .bg(theme::floor())
            .border_r_1()
            .border_color(theme::edge())
            .child(
                chrome_bar(chrome::SIDEBAR_NAV_HEIGHT, theme::floor(), false)
                    .px(px(12.0))
                    .children(TABS.into_iter().map(|(item, label, icon)| {
                        let active = tab == item;
                        underline_tab(("sidebar-tab", item as usize), "sidebar-tab", active, true)
                            .flex_1()
                            .min_w_0()
                            .justify_center()
                            .gap(px(chrome::SMALL_GAP))
                            .text_size(px(12.0))
                            .on_click(cx.listener(move |v, _, w, cx| v.select_sidebar(item, w, cx)))
                            .child(hover_icon(icon, 14.0, "sidebar-tab", active, true))
                            .child(hover_label("sidebar-tab", label))
                            .when_some(changed.filter(|_| item == SidebarTab::Git), |r, c| {
                                r.child(mono_count(c, theme::focus()))
                            })
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(content),
            )
    }

    fn sidebar_resize_handle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("sidebar-resize")
            .absolute()
            .right(px(-3.0))
            .top_0()
            .bottom_0()
            .w(px(6.0))
            .cursor(CursorStyle::ResizeLeftRight)
            .tab_index(0)
            .tooltip(text_tooltip(
                "Resize sidebar · Left/Right arrows · Home to reset",
            ))
            .focus_visible(|s| s.bg(theme::edge_hard()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    v.s.resizing_sidebar = true;
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                let next = match e.keystroke.key.as_str() {
                    "left" => Some((v.sidebar_width - 16.0).max(chrome::SIDEBAR_MIN) as u16),
                    "right" => Some((v.sidebar_width + 16.0).min(chrome::SIDEBAR_MAX) as u16),
                    "home" => None,
                    _ => return,
                };
                if let Some(ws) = &mut v.workspace {
                    ws.sidebar_width = next;
                }
                v.persist(w, cx);
                cx.stop_propagation();
                cx.notify();
            }))
    }

    fn project_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (projects, active_i) = self
            .workspace
            .as_ref()
            .map_or((&[][..], 0), |w| (w.projects.as_slice(), w.active));
        let create_sel = self.s.selector_selected == projects.len();
        let add_sel = self.s.selector_selected == projects.len() + 1;
        let rows = projects.iter().enumerate().map(|(i, proj)| {
            let (name, path_disp, branch, changes, summary) = self.project_info(i, &proj.path, cx);
            let check = div()
                .w(px(chrome::ICON_SIZE))
                .flex_shrink_0()
                .when(active_i == i, |m| m.child(check_mark()));
            selector_row(("choose-project", i), self.s.selector_selected == i, true)
                .tooltip(text_tooltip(path_disp))
                .on_click(cx.listener(move |v, _, w, cx| v.select_project(i, w, cx)))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .when_some(branch, |row, b| {
                    row.child(
                        detail_text(b)
                            .max_w(px(84.0))
                            .flex_shrink_0()
                            .truncate()
                            .font_family(theme::mono()),
                    )
                })
                .children(project_signal_badges(changes, theme::focus(), summary))
                .child(check)
        });
        popup_shell(300.0)
            .id("project-selector-menu")
            .debug_selector(|| "project-selector-menu".into())
            .track_focus(&self.selector_focus)
            .occlude()
            .max_h(px(chrome::MENU_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.selector_scroll)
            .p(px(chrome::SMALL_GAP))
            .text_size(px(chrome::CONTROL_TEXT_SIZE))
            .line_height(px(chrome::CONTROL_LINE_HEIGHT))
            .text_color(theme::bone())
            .border_color(theme::edge_hard())
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                let count = v.workspace.as_ref().map_or(0, |ws| ws.projects.len());
                let total = count + 2;
                match e.keystroke.key.as_str() {
                    "up" | "down" => {
                        let d = if e.keystroke.key == "up" {
                            total - 1
                        } else {
                            1
                        };
                        v.s.selector_selected = (v.s.selector_selected + d) % total;
                    }
                    "tab" => {
                        let d = if e.keystroke.modifiers.shift {
                            total - 1
                        } else {
                            1
                        };
                        v.s.selector_selected = (v.s.selector_selected + d) % total;
                    }
                    "enter" | "space" if v.s.selector_selected < count => {
                        v.select_project(v.s.selector_selected, w, cx);
                    }
                    "enter" | "space" if v.s.selector_selected == count => {
                        v.start_create_project(w, cx);
                    }
                    "enter" | "space" => v.choose_project(w, cx),
                    "escape" => {
                        v.s.selector_open = false;
                        w.focus(&v.selector_trigger_focus);
                    }
                    _ => return,
                }
                v.selector_scroll
                    .scroll_to_item(v.s.selector_selected.min(count));
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down_out(cx.listener(|v, e: &MouseDownEvent, w, cx| {
                if v.s.selector_bounds.is_some_and(|b| b.contains(&e.position)) {
                    return;
                }
                v.s.selector_open = false;
                if v.selector_focus.is_focused(w) {
                    v.focus_active(w, cx);
                }
                cx.notify();
            }))
            .children(rows)
            .child(
                vstack()
                    .mt(px(4.0))
                    .pt(px(4.0))
                    .gap(px(2.0))
                    .border_t_1()
                    .border_color(theme::edge())
                    .child(
                        selector_row(
                            "selector-create-project",
                            create_sel,
                            !self.s.picker_pending,
                        )
                        .on_click_if(
                            !self.s.picker_pending,
                            Self::click(cx, Self::start_create_project),
                        )
                        .child(icon_svg("icons/plus.svg", 14.0, theme::ash()))
                        .child("Create project…"),
                    )
                    .child(
                        selector_row("selector-add-project", add_sel, !self.s.picker_pending)
                            .on_click_if(
                                !self.s.picker_pending,
                                Self::click(cx, Self::choose_project),
                            )
                            .child(icon_svg("icons/folder-open.svg", 14.0, theme::ash()))
                            .child("Add project folder…"),
                    ),
            )
    }

    fn projects_panel(&self, w: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (projects, active_i) = self
            .workspace
            .as_ref()
            .map_or((&[][..], 0), |ws| (ws.projects.as_slice(), ws.active));
        let list_focused = self.sidebar_focus.is_focused(w) && keyboard_in_use();
        let can_add = self.is_available() && !self.s.picker_pending;
        let can_remove = can_add && projects.len() > 1;
        let owner = cx.entity();
        let rows: Vec<_> = projects
            .iter()
            .enumerate()
            .filter_map(|(i, proj)| {
                let live = self.projects.get(i)?;
                if !self.s.project_query.is_empty()
                    && !live.path_lower.contains(&self.s.project_query)
                {
                    return None;
                }
                let sel = active_i == i;
                let (name, path_disp, branch, changes, summary) =
                    self.project_info(i, &proj.path, cx);
                let terms = count_label(summary.count, "terminal");
                let detail = match (branch.as_ref().map(|b| b.as_ref()), live.project_kind) {
                    (Some(b), Some(k)) => format!("{b} · {terms} · {k}"),
                    (Some(b), None) => format!("{b} · {terms}"),
                    (None, Some(k)) => format!("{terms} · {k}"),
                    (None, None) => terms,
                };
                let btn_menu = project_menu_builder(&owner, i, &proj.path, can_remove);
                let ctx_menu = project_menu_builder(&owner, i, &proj.path, can_remove);
                let border = if sel && list_focused {
                    theme::focus()
                } else {
                    rgba(0)
                };
                let h = chrome::ROW_HEIGHT;
                let row = list_row(("project", i), h, sel, border, theme::floor(), true)
                    .group("project-row")
                    .debug_selector(move || format!("project-row-{i}"))
                    .tab_index(0)
                    .relative()
                    .pl(px(chrome::INSET))
                    .pr(px(chrome::SMALL_GAP))
                    .gap(px(chrome::GAP))
                    .active(|s| s.bg(theme::selection()))
                    .focus_visible(|s| s.border_color(theme::focus()))
                    .tooltip(text_tooltip(path_disp))
                    .on_click(cx.listener(move |v, _, w, cx| v.select_project(i, w, cx)))
                    .when(sel, |r| r.child(focus_bar()))
                    .child(icon_svg(
                        "icons/folder.svg",
                        chrome::ICON_SIZE,
                        if sel { theme::bone() } else { theme::ash() },
                    ))
                    .child(
                        vstack()
                            .flex_1()
                            .min_w_0()
                            .gap(px(chrome::ROW_DETAIL_GAP))
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(if sel {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(name),
                            )
                            .child(detail_text(detail).min_w_0().truncate()),
                    )
                    .children(project_signal_badges(changes, theme::focus(), summary))
                    .child(
                        div()
                            .id(("project-actions-tip", i))
                            .flex_shrink_0()
                            .when(!sel, |s| s.invisible())
                            .group_hover("project-row", |s| s.visible())
                            .tooltip(text_tooltip("Project actions"))
                            .child(
                                overflow_btn(("project-actions", i), 28.0)
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .dropdown_menu(move |m, _, _| btn_menu(m)),
                            ),
                    );
                let ctx = row.context_menu(move |m, _, _| ctx_menu(m));
                Some(div().id(("project-row", i)).child(ctx))
            })
            .collect();
        let add_hint = Keymap::global(cx).hint(Shortcut::AddProject);
        let create_icon = hover_icon(
            "icons/plus.svg",
            chrome::ICON_SIZE,
            "create-project",
            false,
            can_add,
        );
        let add_icon = hover_icon(
            "icons/folder-open.svg",
            chrome::ICON_SIZE,
            "add-project",
            false,
            can_add,
        );
        vstack()
            .id("project-sidebar")
            .track_focus(&self.sidebar_focus)
            .tab_index(0)
            .size_full()
            .min_h_0()
            .bg(theme::floor())
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if !v.sidebar_focus.is_focused(w) {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "down" | "up" | "home" | "end" => {
                        v.step_filtered_project(e.keystroke.key.as_str(), w, cx);
                    }
                    "escape" if !v.s.project_query.is_empty() => {
                        v.clear_project_filter(w, cx);
                    }
                    "enter" => {
                        let visible = v.filtered_project_indices();
                        if let Some(a) = v.workspace.as_ref().map(|ws| ws.active)
                            && visible.contains(&a)
                        {
                            v.focus_active(w, cx);
                        } else if let Some(&first) = visible.first() {
                            v.select_project(first, w, cx);
                        }
                    }
                    "delete" => {
                        let visible = v.filtered_project_indices();
                        if let Some(a) = v.workspace.as_ref().map(|ws| ws.active)
                            && visible.contains(&a)
                        {
                            v.remove_project(a, w, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .on_action(cx.listener(|v, _: &gpui_component::input::Escape, w, cx| {
                        v.clear_project_filter(w, cx);
                        w.focus(&v.sidebar_focus);
                        cx.stop_propagation();
                    }))
                    .on_key_down(cx.listener(Self::on_project_filter_key))
                    .child(filter_field(&self.project_filter, 12.0, 8.0)),
            )
            .child(
                vstack()
                    .id("project-list")
                    .track_scroll(&self.project_list_scroll)
                    .flex_1()
                    .min_h_0()
                    .py(px(chrome::SMALL_GAP))
                    .px(px(8.0))
                    .gap(px(4.0))
                    .overflow_y_scroll()
                    .when(rows.is_empty(), |list| {
                        list.child(
                            div()
                                .p(px(8.0))
                                .text_color(theme::ash())
                                .child("No projects match. Clear the filter to see all projects."),
                        )
                    })
                    .children(rows),
            )
            .child(
                vstack()
                    .p(px(12.0))
                    .gap(px(chrome::SMALL_GAP))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme::edge())
                    .child(
                        action_button("create-project", "Create project…", can_add)
                            .debug_selector(|| "create-project".into())
                            .group("create-project")
                            .w_full()
                            .bg(theme::panel_hover())
                            .tooltip(text_tooltip(
                                "Create an empty project folder in your default projects directory",
                            ))
                            .child(create_icon)
                            .on_click_if(can_add, Self::click(cx, Self::start_create_project)),
                    )
                    .child(
                        action_button(
                            "add-project",
                            if self.s.picker_pending {
                                "Opening…"
                            } else {
                                "Add project…"
                            },
                            can_add,
                        )
                        .group("add-project")
                        .w_full()
                        .tooltip(lazy_tooltip(move || {
                            format!("Open an existing folder as a project · {add_hint}").into()
                        }))
                        .child(add_icon)
                        .on_click_if(can_add, Self::click(cx, Self::choose_project)),
                    ),
            )
    }

    fn warning_banner(
        &self,
        warning: String,
        avail: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let action = if self.s.restore_warning.is_some() {
            let ok = avail && !self.s.picker_pending;
            action_button("replace-layout", "Replace saved layout", ok)
                .on_click_if(ok, Self::click(cx, Self::replace_saved_layout))
        } else if self.s.save_failed {
            let ok = avail && !self.s.saving;
            action_button("retry-save", "Retry save", ok)
                .on_click_if(ok, Self::click(cx, Self::persist))
        } else {
            action_button("dismiss-notice", "Dismiss", true).on_click(cx.listener(|v, _, _, cx| {
                v.s.notice = None;
                cx.notify();
            }))
        };
        let w = chrome::SIDEBAR_WIDTH;
        let msg = div()
            .flex_1()
            .min_w(px(w))
            .whitespace_normal()
            .child(warning);
        hstack()
            .flex_shrink_0()
            .px(px(chrome::INSET))
            .py(px(chrome::CONTROL_INSET))
            .flex_wrap()
            .gap(px(chrome::GAP))
            .bg(theme::error_wash())
            .border_t_1()
            .border_color(theme::edge_hard())
            .child(msg)
            .child(action)
    }

    fn status_bar(
        &self,
        sidebar_visible: bool,
        git: StatusGit,
        terminal_count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (branch, changed, sync, line_stats) = git;
        let open_git = cx.listener(|v, _, w, cx| v.show_sidebar(Some(SidebarTab::Git), w, cx));
        let changes_el = changed.filter(|&c| c > 0).map(|count| {
            status_segment("status-changes", true)
                .debug_selector(|| "status-changes".into())
                .flex_shrink_0()
                .tooltip(lazy_tooltip(move || match line_stats {
                    Some(s) => format!(
                        "+{} additions · −{} deletions · Open Git",
                        s.additions, s.deletions
                    )
                    .into(),
                    None => "Open Git".into(),
                }))
                .on_click(cx.listener(|v, _, w, cx| v.show_sidebar(Some(SidebarTab::Git), w, cx)))
                .child(hover_label("status-changes", count_label(count, "change")))
        });
        let (side_chg, main_chg) = if sidebar_visible {
            (changes_el, None)
        } else {
            (None, changes_el)
        };
        let save_status = match (
            self.workspace.is_none(),
            self.layout_blocked(),
            self.s.saving,
        ) {
            (true, _, _) => Some("Loading layout…"),
            (_, true, _) => None,
            (_, _, true) => Some("Saving layout…"),
            _ if self.s.revision != self.s.saved_revision => Some("Unsaved layout"),
            _ => None,
        };
        let sync_text = sync
            .filter(|(a, b)| *a + *b > 0)
            .map(|(a, b)| match (a, b) {
                (a, b) if a > 0 && b > 0 => format!("↑{a} ↓{b}"),
                (a, 0) => format!("↑{a}"),
                (_, b) => format!("↓{b}"),
            });
        let branch_tip = branch.clone();
        let left_w = if sidebar_visible {
            self.sidebar_width
        } else {
            chrome::COLLAPSED_BRAND_WIDTH
        };
        let branch_lbl = hover_label("status-branch", branch)
            .truncate()
            .font_family(theme::mono());
        let term_lbl = hover_label("status-terminals", count_label(terminal_count, "terminal"));
        chrome_bar(chrome::FOOTER_HEIGHT, theme::chrome(), true)
            .id("workspace-status")
            .min_w_0()
            .text_size(px(chrome::DETAIL_TEXT_SIZE))
            .line_height(px(chrome::DETAIL_LINE_HEIGHT))
            .text_color(theme::ash())
            .child(
                hstack()
                    .w(px(left_w))
                    .flex_shrink_0()
                    .h_full()
                    .border_r_1()
                    .border_color(theme::edge())
                    .px(px(chrome::SIDEBAR_INSET))
                    .gap(px(chrome::COMPACT_GAP))
                    .child(
                        status_chip("status-branch", "icons/branch.svg", branch_lbl)
                            .min_w_0()
                            .tooltip(lazy_tooltip(move || {
                                format!("Branch {branch_tip} · Open Git").into()
                            }))
                            .on_click(open_git)
                            .when_some(sync_text, |seg, counts| {
                                seg.child(
                                    hover_label("status-branch", counts)
                                        .flex_shrink_0()
                                        .font_family(theme::mono()),
                                )
                            }),
                    )
                    .child(div().flex_1())
                    .when_some(side_chg, |f, badge| f.child(badge)),
            )
            .child(
                hstack()
                    .flex_1()
                    .min_w_0()
                    .px(px(chrome::TOOLBAR_INSET))
                    .gap(px(chrome::GAP))
                    .child(
                        status_chip("status-terminals", "icons/terminal.svg", term_lbl)
                            .flex_shrink_0()
                            .tooltip(text_tooltip("Focus terminal"))
                            .on_click(Self::click(cx, Self::focus_active)),
                    )
                    .when_some(main_chg, |f, badge| f.child(badge))
                    .when_some(save_status, |f, s| f.child(div().flex_shrink_0().child(s)))
                    .child(div().flex_1())
                    .child(self.update_footer(cx)),
            )
    }
}

fn hstack() -> Div {
    div().flex().items_center()
}

fn vstack() -> Div {
    div().flex().flex_col()
}

fn chrome_bar(h: f32, bg: Rgba, top_border: bool) -> Div {
    let b = hstack().h(px(h)).w_full().flex_shrink_0().bg(bg);
    if top_border {
        b.border_t_1().border_color(theme::edge())
    } else {
        b.border_b_1().border_color(theme::edge())
    }
}

fn tb_icon_btn(id: &'static str, icon: &'static str, size: f32, enabled: bool) -> Stateful<Div> {
    icon_button(id, icon, size, chrome::TAB_LIST_BUTTON, enabled)
}

fn overflow_btn(id: impl Into<ElementId>, size: f32) -> Button {
    Button::new(id).ghost().size(px(size)).p_0().child(icon_svg(
        "icons/overflow.svg",
        chrome::ICON_SIZE,
        theme::ash(),
    ))
}

fn count_label(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn mono_count(count: usize, color: Rgba) -> Div {
    detail_text(count.to_string())
        .flex_shrink_0()
        .font_family(theme::mono())
        .text_color(color)
}

fn hover_icon(path: &'static str, size: f32, group: &'static str, lit: bool, hover: bool) -> Svg {
    icon_svg(path, size, if lit { theme::bone() } else { theme::ash() }).when(hover && !lit, |i| {
        i.group_hover(group, |s| s.text_color(theme::bone()))
    })
}

fn list_row(
    id: impl Into<ElementId>,
    h: f32,
    selected: bool,
    border: Rgba,
    bg: Rgba,
    enabled: bool,
) -> Stateful<Div> {
    hstack()
        .id(id)
        .h(px(h))
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(border)
        .bg(if selected { theme::selection() } else { bg })
        .when(enabled, |r| {
            r.cursor_pointer()
                .when(!selected, |r| r.hover(|s| s.bg(theme::panel_hover())))
        })
        .when(!enabled, |r| r.opacity(0.55))
}

fn selector_row(id: impl Into<ElementId>, selected: bool, enabled: bool) -> Stateful<Div> {
    let border = if selected { theme::focus() } else { rgba(0) };
    list_row(
        id,
        chrome::MENU_ROW_HEIGHT,
        selected,
        border,
        rgba(0),
        enabled,
    )
    .px(px(chrome::COMPACT_GAP))
    .gap(px(chrome::COMPACT_GAP))
}

fn status_chip(id: &'static str, icon: &'static str, label: Div) -> Stateful<Div> {
    status_segment(id, true)
        .child(hover_icon(icon, 12.0, id, false, true))
        .child(label)
}

fn project_tooltip(
    path: &str,
    branch: Option<&str>,
    changes: Option<usize>,
    s: TerminalSummary,
) -> SharedString {
    let mut out = path.to_owned();
    if let Some(b) = branch {
        out.push_str("\nBranch ");
        out.push_str(b);
    }
    if let Some(c) = changes {
        out.push_str(&format!(" · {}", count_label(c, "change")));
    }
    for (n, suffix) in [
        (s.attention, "waiting for attention"),
        (s.failed, "failed"),
        (if s.failed == 0 { s.exited } else { 0 }, "exited"),
    ] {
        if n > 0 {
            out.push_str(&format!("\n{} {suffix}", count_label(n, "terminal")));
        }
    }
    out.into()
}

fn project_menu_builder(
    owner: &Entity<TerminalManager>,
    index: usize,
    path: &Path,
    can_remove: bool,
) -> impl Fn(PopupMenu) -> PopupMenu + 'static {
    let (owner, path) = (owner.clone(), path.to_path_buf());
    move |menu| {
        let (reveal_path, copy_path) = (path.clone(), path.clone());
        menu.item(deferred_menu_item(
            "Open project",
            None,
            &owner,
            move |v, w, cx| {
                v.select_project(index, w, cx);
            },
        ))
        .item(deferred_menu_item(
            "New terminal",
            None,
            &owner,
            move |v, w, cx| {
                if !v.interaction_locked() {
                    v.select_project(index, w, cx);
                    v.on_term(cx, |t, cx| t.add_tab(w, cx));
                }
            },
        ))
        .separator()
        .item(
            menu_item("Reveal in File Explorer", None)
                .on_click(move |_, _, cx| cx.reveal_path(&reveal_path)),
        )
        .item(menu_item("Copy path", None).on_click(move |_, _, cx| {
            let text = copy_path.to_string_lossy().into_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text))
        }))
        .separator()
        .item(
            deferred_menu_item("Remove from Zeod…", None, &owner, move |v, w, cx| {
                v.remove_project(index, w, cx);
            })
            .disabled(!can_remove),
        )
    }
}

fn project_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Accent diamond for an unfocused terminal that rang the bell (distinct from stopped dots).
pub(super) fn attention_mark() -> impl IntoElement {
    icon_svg("icons/agent-diamond.svg", 10.0, theme::focus())
}

fn project_signal_badges(
    changes: Option<usize>,
    change_color: Rgba,
    summary: TerminalSummary,
) -> Vec<AnyElement> {
    let mut badges = Vec::with_capacity(3);
    if let Some(c) = changes {
        badges.push(mono_count(c, change_color).into_any_element());
    }
    if summary.attention > 0 {
        badges.push(attention_mark().into_any_element());
    }
    if summary.failed > 0 || summary.exited > 0 {
        let failed = summary.failed > 0;
        badges.push(
            div()
                .size(px(6.0))
                .flex_shrink_0()
                .rounded_full()
                .when(failed, |d| d.bg(theme::error()))
                .when(!failed, |d| d.border_1().border_color(theme::modified()))
                .into_any_element(),
        );
    }
    badges
}

fn underline_tab(
    id: impl Into<ElementId>,
    group: &'static str,
    active: bool,
    enabled: bool,
) -> Stateful<Div> {
    hstack()
        .id(id)
        .group(group)
        .h_full()
        .pt(px(2.0))
        .flex_shrink_0()
        .border_b_2()
        .border_color(if active { theme::focus() } else { rgba(0) })
        .text_color(if active { theme::bone() } else { theme::ash() })
        .when(!enabled, |t| t.opacity(0.5))
        .when(enabled, |t| {
            t.tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(theme::panel_hover()))
                .active(|s| s.bg(theme::selection()))
                .focus_visible(|s| s.bg(theme::selection()).text_color(theme::bone()))
        })
}

fn status_segment(id: &'static str, interactive: bool) -> Stateful<Div> {
    hstack()
        .id(id)
        .group(id)
        .h(px(22.0))
        .px(px(6.0))
        .gap(px(chrome::COMPACT_GAP))
        .rounded(px(chrome::CONTROL_RADIUS))
        .when(interactive, |s| {
            s.tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(theme::panel_hover()))
                .focus_visible(|s| s.bg(theme::selection()).text_color(theme::bone()))
        })
}

fn window_control(
    id: &'static str,
    icon: &'static str,
    close: bool,
    area: Option<WindowControlArea>,
) -> Stateful<Div> {
    hstack()
        .id(id)
        .group(id)
        .w(px(chrome::WINDOW_CONTROL_WIDTH))
        .h_full()
        .flex_shrink_0()
        .justify_center()
        .border_1()
        .border_color(rgba(0))
        .text_color(theme::ash())
        .tab_index(0)
        .cursor_pointer()
        .when_some(area, |el, a| el.window_control_area(a))
        .hover(move |s| {
            s.bg(if close {
                theme::error()
            } else {
                theme::panel_lift()
            })
        })
        .active(move |s| {
            if close {
                s.bg(theme::error()).opacity(0.82)
            } else {
                s.bg(theme::selection())
            }
        })
        .focus_visible(|s| s.border_color(theme::focus()).text_color(theme::bone()))
        .child(
            icon_svg(icon, chrome::ICON_SIZE, theme::ash()).group_hover(id, move |s| {
                s.text_color(if close {
                    theme::on_accent()
                } else {
                    theme::bone()
                })
            }),
        )
}

impl Render for TerminalManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        macro_rules! on_actions {
            ($el:expr, $($act:ty => |$v:ident, $w:ident, $c:ident| $body:expr),* $(,)?) => {
                $el $(.on_action(cx.listener(|$v, _: &$act, $w, $c| $body)))*
            };
        }
        let vp = f32::from(window.viewport_size().width);
        let def_w = if vp <= 1100.0 {
            chrome::SIDEBAR_MIN
        } else {
            chrome::SIDEBAR_WIDTH
        };
        let max_w = chrome::SIDEBAR_MAX.min((vp - 380.0).max(chrome::SIDEBAR_MIN));
        self.sidebar_width = self
            .workspace
            .as_ref()
            .and_then(|w| w.sidebar_width)
            .map_or(def_w, f32::from)
            .clamp(chrome::SIDEBAR_MIN, max_w);
        let scheduling = self.is_scheduling();
        let sidebar_visible = self.workspace.as_ref().is_some_and(|w| w.sidebar_visible);
        let terminal = self.active_project().map(|p| p.terminal.clone());
        let available = self.is_available();

        // Single read of active project's Git state per frame.
        let git = self
            .active_project()
            .map(|p| {
                let g = p.git.read(cx);
                (
                    SharedString::from(g.branch().unwrap_or("—").to_owned()),
                    g.change_count(),
                    g.sync_counts(),
                    g.status().and_then(GitStatus::line_stats),
                )
            })
            .unwrap_or_else(|| (SharedString::new_static("—"), None, None, None));
        let terminal_count = terminal.as_ref().map_or(0, |t| t.read(cx).terminal_count());
        let warning = self
            .s
            .restore_warning
            .clone()
            .or_else(|| self.s.save_failed.then(|| SAVE_FAIL_ERROR.into()))
            .or_else(|| self.s.notice.clone());

        let root = vstack()
            .id("terminal-manager")
            .key_context("TerminalManager")
            .track_focus(&self.focus_handle)
            .tab_group()
            .relative()
            .size_full()
            .bg(theme::canvas())
            .text_color(theme::bone())
            .font_family(chrome::CHROME_FONT)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(chrome::CHROME_TEXT_SIZE))
            .line_height(px(chrome::CHROME_LINE_HEIGHT))
            .child(watch_pointer())
            .on_mouse_move(cx.listener(Self::on_sidebar_drag))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| v.finish_sidebar_drag(w, cx)),
            )
            .on_key_down(cx.listener(Self::on_root_key_down));
        on_actions!(
            root,
            AddProject => |v, w, cx| v.choose_project(w, cx),
            NewTerminal => |v, w, cx| v.on_term(cx, |t, cx| t.add_tab(w, cx)),
            CloseTerminal => |v, w, cx| v.on_term(cx, |t, cx| t.close_active_tab(w, cx)),
            NextTerminal => |v, w, cx| v.on_term(cx, |t, cx| t.cycle_tab(false, w, cx)),
            PreviousTerminal => |v, w, cx| v.on_term(cx, |t, cx| t.cycle_tab(true, w, cx)),
            NextProject => |v, w, cx| v.cycle_project(false, w, cx),
            PreviousProject => |v, w, cx| v.cycle_project(true, w, cx),
            ToggleProjects => |v, w, cx| v.toggle_sidebar(w, cx),
            OpenSettings => |v, w, cx| v.open_settings(w, cx),
            FocusProjects => |v, w, cx| v.show_sidebar(None, w, cx),
        )
        .child(self.titlebar(sidebar_visible, available, window, cx))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .when(sidebar_visible && !scheduling, |body| {
                    body.child(
                        div()
                            .relative()
                            .h_full()
                            .flex_shrink_0()
                            .child(self.sidebar(git.1, window, cx))
                            .child(self.sidebar_resize_handle(cx)),
                    )
                })
                .child(
                    div()
                        .id("terminal-content-slot")
                        .debug_selector(|| "terminal-content-slot".into())
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .when(!scheduling, |b| b.when_some(terminal, |b, t| b.child(t)))
                        .when(scheduling, |b| {
                            b.child(pane_placeholder("Starting the update…"))
                        })
                        .when(self.workspace.is_none() && !scheduling, |b| {
                            b.flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(chrome::GAP))
                                .text_color(theme::ash())
                                .child(icon_svg(
                                    "icons/terminal.svg",
                                    chrome::ICON_SIZE,
                                    theme::ash(),
                                ))
                                .child("Opening projects…")
                        }),
                ),
        )
        .when_some(warning, |root, w| {
            root.child(self.warning_banner(w, available, cx))
        })
        .child(self.status_bar(sidebar_visible, git, terminal_count, cx))
        .when_some(self.settings.as_ref(), |root, (settings, _)| {
            root.child(deferred(settings.clone()).with_priority(2))
        })
        .when_some(self.create_project.as_ref(), |root, (dialog, _)| {
            root.child(deferred(dialog.clone()).with_priority(2))
        })
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::services::test_support::TestDir;

    #[gpui::test]
    async fn projects_sidebar_up_down_respects_filter_and_tab_switch_clears_filter(
        cx: &mut TestAppContext,
    ) {
        let dir = TestDir::new("projects-filter-nav");
        let alpha = dir.join("alpha-app");
        let beta = dir.join("beta-tool");
        let gamma = dir.join("alpha-web");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        std::fs::create_dir_all(&gamma).unwrap();

        cx.update(FileEditor::initialize);
        cx.update(TerminalManager::bind_keys);
        let initial = alpha.clone();
        let storage = dir.join("workspace.json");
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<TerminalManager>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_init = std::rc::Rc::clone(&slot);
        let (_, vcx) = cx.add_window_view(move |window, cx| {
            let mgr = cx.new(|cx| TerminalManager::new(initial, None, storage, window, cx));
            *slot_init.borrow_mut() = Some(mgr.clone());
            gpui_component::Root::new(mgr, window, cx)
        });
        let manager = slot.borrow().clone().unwrap();
        vcx.run_until_parked();

        vcx.update_window_entity(&manager, |m, w, cx| {
            m.open_project_path(beta.clone(), w, cx);
            m.open_project_path(gamma.clone(), w, cx);
            m.select_project(0, w, cx);
            m.select_sidebar(SidebarTab::Projects, w, cx);
            m.project_filter
                .update(cx, |i, cx| i.set_value("alpha", w, cx));
            m.s.project_query = "alpha".into();
            w.focus(&m.sidebar_focus);
            cx.notify();
        });
        vcx.run_until_parked();

        // Down skips hidden "beta-tool" (index 1) and lands directly on "alpha-web" (index 2).
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        vcx.read_entity(&manager, |m, _| {
            assert_eq!(m.workspace.as_ref().unwrap().active, 2);
        });

        // Verify #project-sidebar is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        let mut saw_sidebar = false;
        let mut saw_selector = false;
        for _ in 0..32 {
            vcx.update(|w, _| w.focus_next());
            vcx.update_window_entity(&manager, |m, w, _| {
                saw_sidebar |= m.sidebar_focus.is_focused(w);
                saw_selector |= m.selector_trigger_focus.is_focused(w);
            });
        }
        assert!(saw_sidebar, "Projects sidebar must be reachable via Tab");
        assert!(
            saw_selector,
            "Project selector button must be reachable via Tab"
        );

        // Switching sidebar tabs clears the project filter.
        vcx.update_window_entity(&manager, |m, w, cx| {
            m.select_sidebar(SidebarTab::Files, w, cx);
        });
        vcx.read_entity(&manager, |m, cx| {
            assert!(m.s.project_query.is_empty());
            assert!(m.project_filter.read(cx).value().is_empty());
        });
    }
}
