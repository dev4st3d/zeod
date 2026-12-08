//! Project ownership and terminal navigation; shells and persistence run off the UI thread.

use gpui_component::{
    button::{Button, ButtonVariants},
    input::{InputEvent, InputState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenu},
};
use std::path::PathBuf;

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    PathPromptOptions, Pixels, PromptLevel, Render, ScrollHandle, SharedString, Subscription, Task,
    Window, WindowBounds, WindowControlArea, actions, anchored, deferred, div, prelude::*, px, svg,
};

use super::checklist::ChecklistView;
use super::controls::{
    FocusVisible, action_button, check_mark, focus_bar, hover_label, keyboard_in_use, menu_item,
    text_tooltip, watch_keyboard, watch_pointer,
};
use super::project_panels::{FilesPanel, GitPanel, ProjectPanelEvent};
use super::settings::{SettingsEvent, SettingsPanel};
use super::shortcuts;
use super::terminal::{TerminalPanelEvent, TerminalView};
use crate::fonts;
use crate::services::{
    app_update::{self, CheckOutcome, PrepareOutcome, ScheduleOutcome},
    keymap::{self, Keymap, Shortcut, ShortcutGroup},
    terminal_font::{self, TerminalFont},
    terminal_shell::{self, TerminalShell},
    terminal_workspace::TerminalWorkspace,
    window_state::{self, SavedWindow, WindowMode},
};
use crate::theme;
use crate::theme::terminal_manager as chrome;

const APPEARANCE_SAVE_ERROR: &str =
    "The theme changed, but its preference could not be saved. Choose the theme again to retry.";
const APPEARANCE_LOAD_ERROR: &str =
    "The saved theme could not be read. Choose a theme to save a new preference.";
const FONT_LOAD_ERROR: &str =
    "The saved terminal font could not be read. Choose a font to save a new preference.";
const SHELL_LOAD_ERROR: &str = "The saved terminal shell could not be read. Choose a shell in Settings to save a new preference.";
const KEYMAP_LOAD_ERROR: &str =
    "The saved shortcuts could not be read. Change a shortcut to save a new set.";
const PREFERENCES_SAVE_ERROR: &str =
    "A setting changed, but it could not be saved. Change a setting again to retry.";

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
        ToggleChecklist,
        FocusProjects,
        OpenSettings,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateState {
    Checking,
    Current,
    Available(String),
    Downloading,
    Prepared(String),
    Scheduling,
    Unavailable,
    Error(String),
}

/// Revisions of the terminal font, shell, and shortcut preferences. A file is written
/// when its revision is ahead of the last revision known to be on disk.
#[derive(Default)]
struct PreferenceSaves {
    font_revision: u64,
    font_saved: u64,
    shell_revision: u64,
    shell_saved: u64,
    keymap_revision: u64,
    keymap_saved: u64,
    saving: bool,
}

impl PreferenceSaves {
    fn any_dirty(&self) -> bool {
        self.font_revision != self.font_saved
            || self.shell_revision != self.shell_saved
            || self.keymap_revision != self.keymap_saved
    }
}

struct ProjectTerminals {
    terminal: Entity<TerminalView>,
    _subscription: Subscription,
    files: Entity<FilesPanel>,
    checklist: Entity<ChecklistView>,
    git: Entity<GitPanel>,
    sidebar_tab: SidebarTab,
    project_kind: Option<&'static str>,
    _panel_subscriptions: Vec<Subscription>,
}

pub(crate) struct TerminalManager {
    workspace: Option<TerminalWorkspace>,
    projects: Vec<ProjectTerminals>,
    storage_path: PathBuf,
    focus_handle: FocusHandle,
    sidebar_focus: FocusHandle,
    sidebar_width: f32,
    resizing_sidebar: bool,
    project_filter: Option<Entity<InputState>>,
    project_query: String,
    _project_filter_subscription: Option<Subscription>,
    notice: Option<String>,
    restore_warning: Option<String>,
    save_failed: bool,
    picker_pending: bool,
    prompt_pending: bool,
    saving: bool,
    _save_debounce: Option<Task<()>>,
    revision: u64,
    saved_revision: u64,
    close_after_save: bool,
    selector_open: bool,
    selector_focus: FocusHandle,
    selector_trigger_focus: FocusHandle,
    selector_bounds: Option<Bounds<Pixels>>,
    selector_scroll: ScrollHandle,
    selector_selected: usize,
    project_tabs_scroll: ScrollHandle,
    project_list_scroll: ScrollHandle,
    appearance_revision: u64,
    appearance_saving: bool,
    settings: Option<Entity<SettingsPanel>>,
    _settings_subscription: Option<Subscription>,
    preferences: PreferenceSaves,
    discard_on_close: bool,
    pending_close: Option<PendingClose>,
    update_state: UpdateState,
    update_generation: u64,
    update_restart_pending: bool,
    update_scheduling: bool,
    window_bounds: Option<SavedWindow>,
    _window_save_task: Option<Task<()>>,
    _bounds_subscription: Subscription,
}

impl TerminalManager {
    pub(crate) fn bind_keys(cx: &mut App) {
        ChecklistView::bind_keys(cx);
        shortcuts::bind_group(cx, ShortcutGroup::Workbench);
        SettingsPanel::bind_keys(cx);
        shortcuts::disable_shift_tab(cx);
        watch_keyboard(cx);
    }

    pub(crate) fn new(
        initial: PathBuf,
        requested_project: Option<PathBuf>,
        storage_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let load_path = storage_path.clone();
        let appearance_path = storage_path.with_file_name("appearance.json");
        let font_path = storage_path.with_file_name("terminal-font.json");
        let shell_path = storage_path.with_file_name("terminal-shell.json");
        let keymap_path = storage_path.with_file_name("keybindings.json");
        let load = cx.background_executor().spawn(async move {
            (
                TerminalWorkspace::load(&load_path, &initial),
                crate::services::appearance::load(&appearance_path),
                terminal_font::load(&font_path),
                terminal_shell::load(&shell_path),
                keymap::load(&keymap_path),
            )
        });
        cx.spawn_in(window, async move |view, cx| {
            let ((mut workspace, warning), appearance, font, shell, keymap) = load.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.appearance_revision == 0 {
                        match appearance {
                            Ok(appearance) => {
                                theme::set_appearance(appearance);
                                super::file_editor::FileEditor::apply_appearance(cx);
                            }
                            Err(error) => {
                                eprintln!("Appearance preference could not be read: {error}");
                                view.add_notice(APPEARANCE_LOAD_ERROR);
                            }
                        }
                    }
                    // A setting changed before the files arrived wins over the saved one.
                    if view.preferences.font_revision == 0 {
                        match font {
                            Ok(font) => view.install_font(font, cx),
                            Err(error) => {
                                eprintln!("Terminal font preference could not be read: {error}");
                                view.add_notice(FONT_LOAD_ERROR);
                            }
                        }
                    }
                    if view.preferences.shell_revision == 0 {
                        match shell {
                            Ok(shell) => view.install_shell(shell, cx),
                            Err(error) => {
                                eprintln!("Terminal shell preference could not be read: {error}");
                                view.add_notice(SHELL_LOAD_ERROR);
                            }
                        }
                    }
                    if view.preferences.keymap_revision == 0 {
                        match keymap {
                            Ok(keymap) => view.apply_keymap(keymap, cx),
                            Err(error) => {
                                eprintln!("Shortcut preference could not be read: {error}");
                                view.add_notice(KEYMAP_LOAD_ERROR);
                            }
                        }
                    }
                    let mutated = if let Some(dir) = requested_project {
                        workspace.insert_project(dir);
                        true
                    } else {
                        false
                    };
                    view.restore_warning = warning;
                    view.workspace = Some(workspace);
                    view.restore_terminals(window, cx);
                    if mutated {
                        view.start_save(window, cx);
                    } else {
                        view.saved_revision = view.revision;
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let initial_bounds = Self::capture_window_bounds(window, None);
        let mut manager = Self {
            workspace: None,
            projects: Vec::new(),
            storage_path,
            focus_handle,
            sidebar_focus: cx.focus_handle(),
            sidebar_width: chrome::SIDEBAR_WIDTH,
            resizing_sidebar: false,
            project_filter: None,
            project_query: String::new(),
            _project_filter_subscription: None,
            notice: None,
            restore_warning: None,
            save_failed: false,
            picker_pending: false,
            prompt_pending: false,
            saving: false,
            _save_debounce: None,
            revision: 1,
            saved_revision: 0,
            close_after_save: false,
            selector_open: false,
            selector_focus: cx.focus_handle(),
            selector_trigger_focus: cx.focus_handle(),
            selector_bounds: None,
            selector_scroll: ScrollHandle::new(),
            selector_selected: 0,
            project_tabs_scroll: ScrollHandle::new(),
            project_list_scroll: ScrollHandle::new(),
            appearance_revision: 0,
            appearance_saving: false,
            settings: None,
            _settings_subscription: None,
            preferences: PreferenceSaves::default(),
            discard_on_close: false,
            pending_close: None,
            update_state: UpdateState::Unavailable,
            update_generation: 0,
            update_restart_pending: false,
            update_scheduling: false,
            window_bounds: initial_bounds,
            _window_save_task: None,
            _bounds_subscription: cx
                .observe_window_bounds(window, |view, window, cx| view.resize(window, cx)),
        };
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Find project…"));
        manager._project_filter_subscription = Some(cx.subscribe(
            &filter,
            |view, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.project_query = input.read(cx).value().to_lowercase();
                    cx.notify();
                }
            },
        ));
        manager.project_filter = Some(filter);
        manager.check_for_updates(window, cx);
        manager
    }

    fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Downloading | UpdateState::Scheduling
        ) {
            return;
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        self.update_state = UpdateState::Checking;
        let check = cx
            .background_executor()
            .spawn(async { app_update::check_for_update() });
        cx.spawn_in(window, async move |view, cx| {
            let result = check.await;
            let _ = cx.update(|_, cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.update_generation != generation {
                        return;
                    }
                    view.update_state = match result {
                        Ok(CheckOutcome::Current) => UpdateState::Current,
                        Ok(CheckOutcome::Available { version }) => UpdateState::Available(version),
                        Ok(CheckOutcome::Prepared { version }) => UpdateState::Prepared(version),
                        Ok(CheckOutcome::Unavailable) => UpdateState::Unavailable,
                        Err(error) => UpdateState::Error(error.message().into()),
                    };
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn prepare_and_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_scheduling || self.prompt_pending || self.picker_pending {
            return;
        }
        if matches!(self.update_state, UpdateState::Prepared(_)) {
            self.request_update_restart(window, cx);
            return;
        }
        if !matches!(
            self.update_state,
            UpdateState::Available(_) | UpdateState::Error(_)
        ) {
            return;
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        self.update_state = UpdateState::Downloading;
        let prepare = cx
            .background_executor()
            .spawn(async { app_update::prepare_update() });
        cx.spawn_in(window, async move |view, cx| {
            let result = prepare.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.update_generation != generation {
                        return;
                    }
                    match result {
                        Ok(PrepareOutcome::Prepared { version }) => {
                            view.update_state = UpdateState::Prepared(version);
                            view.request_update_restart(window, cx);
                        }
                        Ok(PrepareOutcome::Current) => view.update_state = UpdateState::Current,
                        Ok(PrepareOutcome::Unavailable) => {
                            view.update_state = UpdateState::Unavailable
                        }
                        Err(error) => {
                            view.update_state = UpdateState::Error(error.message().into())
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn request_update_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.is_none()
            || self.update_scheduling
            || self.prompt_pending
            || self.picker_pending
            || self.close_after_save
            || self.pending_close.is_some()
            || !matches!(self.update_state, UpdateState::Prepared(_))
        {
            return;
        }
        self.discard_on_close = false;
        if self.projects.iter().any(|project| {
            project.terminal.read(cx).has_dirty_files(cx)
                || project.terminal.read(cx).has_saving_files(cx)
        }) {
            self.confirm_dirty_close(PendingClose::UpdateRestart, window, cx);
        } else {
            self.finish_close_intent(PendingClose::UpdateRestart, window, cx);
        }
    }

    fn begin_update_persistence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.restore_warning.is_some() || self.save_failed {
            self.notice = Some(
                "Zeod needs to save the latest layout before restarting. Resolve the layout warning and try again."
                    .into(),
            );
            return;
        }
        self.update_restart_pending = true;
        self.close_after_save = true;
        self.persist(window, cx);
    }

    fn schedule_prepared_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let UpdateState::Prepared(version) = &self.update_state else {
            self.update_restart_pending = false;
            self.close_after_save = false;
            return;
        };
        let version = version.clone();
        self.update_scheduling = true;
        self.update_state = UpdateState::Scheduling;
        self.selector_open = false;
        window.focus(&self.focus_handle);
        cx.notify();
        let schedule_version = version.clone();
        let schedule = cx
            .background_executor()
            .spawn(async move { app_update::schedule_prepared_update(&schedule_version) });
        cx.spawn_in(window, async move |view, cx| {
            let result = schedule.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    match result {
                        Ok(ScheduleOutcome::Scheduled) => {
                            window.remove_window();
                            return;
                        }
                        Ok(ScheduleOutcome::Unavailable) => {
                            view.release_update_schedule(UpdateState::Unavailable, None);
                        }
                        Ok(ScheduleOutcome::NotPrepared) => {
                            view.release_update_schedule(
                                UpdateState::Error(
                                    "The prepared update is no longer available. Check for updates and try again."
                                        .into(),
                                ),
                                None,
                            );
                        }
                        Err(error) => {
                            // The cached package stays ready for the next explicit restart.
                            view.release_update_schedule(
                                UpdateState::Prepared(version.clone()),
                                Some(error.message().into()),
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn release_update_schedule(&mut self, state: UpdateState, notice: Option<String>) {
        self.update_state = state;
        self.notice = notice;
        self.update_scheduling = false;
        self.update_restart_pending = false;
        self.close_after_save = false;
        self.discard_on_close = false;
        self.pending_close = None;
    }

    /// An update restart or the settings dialog owns input until it finishes.
    fn interaction_locked(&self) -> bool {
        self.update_scheduling || self.settings.is_some()
    }

    fn restore_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        let layouts = workspace.projects.clone();
        for project in layouts {
            self.push_terminal(
                project.path,
                project.tab_count,
                project.active_tab,
                window,
                cx,
            );
        }
        self.resize(window, cx);
        self.focus_active(window, cx);
    }

    fn choose_appearance(
        &mut self,
        appearance: theme::Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_scheduling {
            return;
        }
        theme::set_appearance(appearance);
        super::file_editor::FileEditor::apply_appearance(cx);
        for project in &self.projects {
            project
                .terminal
                .update(cx, |pane, cx| pane.apply_appearance(cx));
            project.files.update(cx, |_, cx| cx.notify());
            project.git.update(cx, |_, cx| cx.notify());
            project.checklist.update(cx, |_, cx| cx.notify());
        }
        self.appearance_revision = self.appearance_revision.wrapping_add(1);
        self.save_appearance(window, cx);
        // Keep keyboard focus inside Settings while the dialog owns input.
        if self.settings.is_none() {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    fn save_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.appearance_saving {
            return;
        }
        self.appearance_saving = true;
        let revision = self.appearance_revision;
        let appearance = theme::appearance();
        let path = self.storage_path.with_file_name("appearance.json");
        let save = cx
            .background_executor()
            .spawn(async move { crate::services::appearance::save(&path, appearance) });
        cx.spawn_in(window, async move |view, cx| {
            let result = save.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.appearance_saving = false;
                    if let Err(error) = result {
                        eprintln!("Appearance preference could not be saved: {error}");
                        view.add_notice(APPEARANCE_SAVE_ERROR);
                        view.close_after_save = false;
                    } else {
                        view.remove_notice(APPEARANCE_SAVE_ERROR);
                        view.remove_notice(APPEARANCE_LOAD_ERROR);
                    }
                    // Serialize writes so a slow previous choice cannot overwrite the latest one.
                    if view.appearance_revision != revision {
                        view.save_appearance(window, cx);
                    } else if view.close_after_save {
                        view.complete_window_close(window, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn add_notice(&mut self, message: &str) {
        match &mut self.notice {
            Some(existing) if existing.contains(message) => {}
            Some(existing) => {
                existing.push(' ');
                existing.push_str(message);
            }
            None => self.notice = Some(message.to_owned()),
        }
    }

    fn remove_notice(&mut self, message: &str) {
        let Some(existing) = &mut self.notice else {
            return;
        };
        let cleaned = existing
            .replace(message, "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if cleaned.is_empty() {
            self.notice = None;
        } else {
            *existing = cleaned;
        }
    }

    /// Use a saved font, falling back for this session when it is no longer installed.
    /// The file is left alone until the user changes a setting.
    fn install_font(&mut self, font: TerminalFont, cx: &mut Context<Self>) {
        let font = if fonts::is_installed(cx, &font.family) {
            font
        } else {
            self.add_notice(&format!(
                "The terminal font “{}” is not installed, so terminals use {}.",
                font.family,
                terminal_font::DEFAULT_FAMILY
            ));
            font.with_family(terminal_font::DEFAULT_FAMILY.into())
        };
        self.apply_font(font, cx);
    }

    fn apply_font(&mut self, font: TerminalFont, cx: &mut Context<Self>) {
        cx.set_global(font);
        for project in &self.projects {
            project
                .terminal
                .update(cx, |pane, cx| pane.apply_terminal_font(cx));
        }
    }

    /// Use a saved shell, falling back to the system default if its executable was removed.
    fn install_shell(&mut self, shell: TerminalShell, cx: &mut Context<Self>) {
        let shell = if terminal_shell::is_available(&shell) {
            shell
        } else {
            self.add_notice(&format!(
                "The saved shell “{}” is no longer installed, so new terminals use the system default.",
                shell.label()
            ));
            TerminalShell::default()
        };
        self.apply_shell(shell, cx);
    }

    fn apply_shell(&mut self, shell: TerminalShell, cx: &mut Context<Self>) {
        cx.set_global(shell);
    }

    fn apply_keymap(&mut self, keymap: Keymap, cx: &mut Context<Self>) {
        let previous = Keymap::global(cx).clone();
        let current = keymap.clone();
        cx.set_global(keymap);
        shortcuts::rebind(cx, &previous, &current);
    }

    fn set_font(&mut self, font: TerminalFont, window: &mut Window, cx: &mut Context<Self>) {
        self.preferences.font_revision = self.preferences.font_revision.wrapping_add(1);
        self.apply_font(font, cx);
        self.save_preferences(window, cx);
        cx.notify();
    }

    fn set_shell(&mut self, shell: TerminalShell, window: &mut Window, cx: &mut Context<Self>) {
        self.preferences.shell_revision = self.preferences.shell_revision.wrapping_add(1);
        self.apply_shell(shell, cx);
        self.save_preferences(window, cx);
        cx.notify();
    }

    fn set_keymap(&mut self, keymap: Keymap, window: &mut Window, cx: &mut Context<Self>) {
        self.preferences.keymap_revision = self.preferences.keymap_revision.wrapping_add(1);
        self.apply_keymap(keymap, cx);
        self.save_preferences(window, cx);
        cx.notify();
    }

    /// Write whichever preference files are behind. Writes are serialized, so a
    /// slow earlier write cannot overwrite a newer choice.
    fn save_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saves = &mut self.preferences;
        let font_dirty = saves.font_revision != saves.font_saved;
        let shell_dirty = saves.shell_revision != saves.shell_saved;
        let keymap_dirty = saves.keymap_revision != saves.keymap_saved;
        if saves.saving || !(font_dirty || shell_dirty || keymap_dirty) {
            return;
        }
        saves.saving = true;
        let (font_revision, shell_revision, keymap_revision) = (
            saves.font_revision,
            saves.shell_revision,
            saves.keymap_revision,
        );
        let font = font_dirty.then(|| TerminalFont::global(cx).clone());
        let shell = shell_dirty.then(|| TerminalShell::global(cx).clone());
        let keymap = keymap_dirty.then(|| Keymap::global(cx).clone());
        let font_path = self.storage_path.with_file_name("terminal-font.json");
        let shell_path = self.storage_path.with_file_name("terminal-shell.json");
        let keymap_path = self.storage_path.with_file_name("keybindings.json");
        let save = cx.background_executor().spawn(async move {
            (
                font.map(|font| terminal_font::save(&font_path, &font)),
                shell.map(|shell| terminal_shell::save(&shell_path, &shell)),
                keymap.map(|keymap| keymap::save(&keymap_path, &keymap)),
            )
        });
        cx.spawn_in(window, async move |view, cx| {
            let (font, shell, keymap) = save.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    let mut failed = false;
                    view.preferences.saving = false;
                    match font {
                        Some(Ok(())) => view.preferences.font_saved = font_revision,
                        Some(Err(error)) => {
                            eprintln!("Terminal font preference could not be saved: {error}");
                            failed = true;
                        }
                        None => {}
                    }
                    match shell {
                        Some(Ok(())) => view.preferences.shell_saved = shell_revision,
                        Some(Err(error)) => {
                            eprintln!("Terminal shell preference could not be saved: {error}");
                            failed = true;
                        }
                        None => {}
                    }
                    match keymap {
                        Some(Ok(())) => view.preferences.keymap_saved = keymap_revision,
                        Some(Err(error)) => {
                            eprintln!("Shortcut preference could not be saved: {error}");
                            failed = true;
                        }
                        None => {}
                    }
                    if failed {
                        view.add_notice(PREFERENCES_SAVE_ERROR);
                    } else {
                        view.remove_notice(PREFERENCES_SAVE_ERROR);
                        view.save_preferences(window, cx);
                        if view.close_after_save {
                            view.complete_window_close(window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.is_none()
            || self.interaction_locked()
            || self.prompt_pending
            || self.picker_pending
            || self.close_after_save
            || self.pending_close.is_some()
        {
            return;
        }
        self.selector_open = false;
        let panel = cx.new(SettingsPanel::new);
        self._settings_subscription = Some(cx.subscribe_in(
            &panel,
            window,
            |view, _, event: &SettingsEvent, window, cx| view.on_settings_event(event, window, cx),
        ));
        let focus = panel.read(cx).focus_handle().clone();
        self.settings = Some(panel);
        window.focus(&focus);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_none() {
            return;
        }
        self._settings_subscription = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn on_settings_event(
        &mut self,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SettingsEvent::AppearanceChanged(appearance) => {
                self.choose_appearance(*appearance, window, cx);
            }
            SettingsEvent::FontChanged(font) => self.set_font(font.clone(), window, cx),
            SettingsEvent::ShellChanged(shell) => self.set_shell(shell.clone(), window, cx),
            SettingsEvent::Closed => self.close_settings(window, cx),
            SettingsEvent::ShortcutChanged(shortcut, keystroke) => {
                let mut keymap = Keymap::global(cx).clone();
                // The dialog checked this chord already; a late conflict keeps the old binding.
                if keymap.assign(*shortcut, keystroke).is_ok() {
                    self.set_keymap(keymap, window, cx);
                }
            }
            SettingsEvent::ShortcutReset(shortcut) => {
                let mut keymap = Keymap::global(cx).clone();
                keymap.reset(*shortcut);
                self.set_keymap(keymap, window, cx);
            }
            SettingsEvent::AllShortcutsReset => {
                let mut keymap = Keymap::global(cx).clone();
                keymap.reset_all();
                self.set_keymap(keymap, window, cx);
            }
        }
    }

    fn push_terminal(
        &mut self,
        path: PathBuf,
        count: usize,
        active: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (grid, tab_titles) = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.projects.iter().find(|p| p.path == path))
            .map(|project| (project.grid.clone(), project.tab_titles.clone()))
            .unwrap_or_default();
        let terminal = cx.new(|cx| {
            let mut terminal = TerminalView::new(path.clone(), cx);
            terminal.restore_layout(count, active, cx);
            terminal.restore_tab_titles(&tab_titles, cx);
            terminal.restore_grid(grid, cx);
            terminal
        });
        let project_path = path.clone();
        let subscription = cx.subscribe_in(
            &terminal,
            window,
            move |view, terminal, event, window, cx| {
                if let TerminalPanelEvent::Review { file, action } = event {
                    if let Some(project) = view
                        .projects
                        .iter()
                        .find(|project| project.terminal.entity_id() == terminal.entity_id())
                    {
                        project
                            .git
                            .update(cx, |git, cx| git.dispatch_review(file, action, window, cx));
                    }
                    return;
                }
                if matches!(event, TerminalPanelEvent::FilesSaved) {
                    if let Some(project) = view
                        .projects
                        .iter()
                        .find(|project| project.terminal.entity_id() == terminal.entity_id())
                    {
                        project.git.clone().update(cx, |git, cx| git.refresh(cx));
                    }
                    return;
                }
                if matches!(event, TerminalPanelEvent::ContentChanged) {
                    view.on_content_changed(window, cx);
                    cx.notify();
                    return;
                }
                if matches!(event, TerminalPanelEvent::CloseRequested) {
                    terminal.update(cx, |terminal, cx| terminal.activate(cx));
                }
                let (count, active) = terminal.read(cx).layout_snapshot();
                let tab_titles = terminal.read(cx).tab_titles_snapshot(cx);
                let grid = terminal.read(cx).grid_snapshot();
                if let Some(workspace) = &mut view.workspace
                    && let Some(project) = workspace
                        .projects
                        .iter_mut()
                        .find(|project| project.path == path)
                {
                    project.update_layout(count, active);
                    project.update_tab_titles(tab_titles);
                    project.grid = grid;
                }
                view.persist(window, cx);
                cx.notify();
            },
        );
        let reminders = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.projects.iter().find(|p| p.path == project_path))
            .map(|project| project.checklist.clone())
            .unwrap_or_default();
        let checklist = cx.new(|cx| ChecklistView::new(reminders, window, cx));
        let checklist_path = project_path.clone();
        let checklist_subscription =
            cx.subscribe_in(&checklist, window, move |view, checklist, _, window, cx| {
                if let Some(workspace) = &mut view.workspace
                    && let Some(project) = workspace
                        .projects
                        .iter_mut()
                        .find(|p| p.path == checklist_path)
                {
                    project.checklist = checklist.read(cx).snapshot();
                }
                view.on_content_changed(window, cx);
                view.persist(window, cx);
                cx.notify();
            });
        let files =
            cx.new(|cx| FilesPanel::new(project_path.clone(), terminal.downgrade(), window, cx));
        let kind_path = project_path.clone();
        let git = cx.new(|cx| GitPanel::new(project_path, terminal.downgrade(), window, cx));
        let file_pane = terminal.clone();
        let file_subscription =
            cx.subscribe_in(&files, window, move |view, _, event, window, cx| {
                view.open_panel_item(&file_pane, event, window, cx);
            });
        let git_pane = terminal.clone();
        let git_subscription = cx.subscribe_in(&git, window, move |view, _, event, window, cx| {
            view.open_panel_item(&git_pane, event, window, cx);
        });
        let observed_files = files.clone();
        let mut last_status_revision = 0u64;
        let mut last_sync = None;
        let git_observation = cx.observe(&git, move |_, git, cx| {
            let (status_revision, sync, status) = {
                let git = git.read(cx);
                let rev = git.status_revision();
                let sync = git.sync_counts();
                let status = (rev != last_status_revision).then(|| git.status().cloned());
                (rev, sync, status)
            };
            if let Some(status) = status {
                last_status_revision = status_revision;
                last_sync = sync;
                match status {
                    Some(status) => {
                        observed_files.update(cx, |files, cx| files.set_git_status(&status, cx));
                    }
                    None => {
                        observed_files.update(cx, |files, cx| files.clear_git_status(cx));
                    }
                }
                cx.notify();
            } else if sync != last_sync {
                last_sync = sync;
                cx.notify();
            }
        });
        let terminal_id = terminal.entity_id();
        let kind_task = cx
            .background_executor()
            .spawn(async move { crate::services::project_files::project_kind(&kind_path) });
        cx.spawn(async move |view, cx| {
            let kind = kind_task.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(project) = view
                    .projects
                    .iter_mut()
                    .find(|project| project.terminal.entity_id() == terminal_id)
                {
                    project.project_kind = kind;
                    cx.notify();
                }
            });
        })
        .detach();
        self.projects.push(ProjectTerminals {
            terminal,
            _subscription: subscription,
            files,
            checklist,
            git,
            sidebar_tab: SidebarTab::Files,
            project_kind: None,
            _panel_subscriptions: vec![
                file_subscription,
                git_subscription,
                git_observation,
                checklist_subscription,
            ],
        });
    }

    fn active_terminal(&self) -> Option<Entity<TerminalView>> {
        self.workspace
            .as_ref()
            .and_then(|workspace| self.projects.get(workspace.active))
            .map(|project| project.terminal.clone())
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.active_terminal() {
            terminal.update(cx, |terminal, cx| terminal.focus(window, cx));
        }
        self.activate_sidebar(cx);
        if let Some(project) = self.active_project() {
            project.git.clone().update(cx, |git, cx| git.activate(cx));
        }
        if let Some(workspace) = &self.workspace {
            let name = project_name(&workspace.projects[workspace.active].path);
            window.set_window_title(&format!("{name} — Zeod"));
        }
    }

    fn capture_window_bounds(
        window: &Window,
        previous: Option<SavedWindow>,
    ) -> Option<SavedWindow> {
        let valid_rect = |bounds: Bounds<Pixels>| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            (width >= window_state::MIN_WINDOW_WIDTH && height >= window_state::MIN_WINDOW_HEIGHT)
                .then_some((
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    width,
                    height,
                ))
        };
        match window.window_bounds() {
            WindowBounds::Windowed(bounds) => valid_rect(bounds)
                .map(|(x, y, width, height)| SavedWindow {
                    x,
                    y,
                    width,
                    height,
                    mode: WindowMode::Windowed,
                })
                .or(previous),
            WindowBounds::Maximized(bounds) => valid_rect(bounds)
                .map(|(x, y, width, height)| SavedWindow {
                    x,
                    y,
                    width,
                    height,
                    mode: WindowMode::Maximized,
                })
                .or_else(|| {
                    previous.map(|prev| SavedWindow {
                        mode: WindowMode::Maximized,
                        ..prev
                    })
                }),
            WindowBounds::Fullscreen(_) => previous,
        }
    }

    fn schedule_window_state_save(&mut self, cx: &mut Context<Self>) {
        if self.storage_path.as_os_str().is_empty() {
            return;
        }
        let Some(saved) = self.window_bounds else {
            return;
        };
        let path = self.storage_path.with_file_name("window-state.json");
        self._window_save_task = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            let _ = cx
                .background_executor()
                .spawn(async move { window_state::save(&path, saved) })
                .await;
        }));
    }

    fn resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = Self::capture_window_bounds(window, self.window_bounds);
        if next != self.window_bounds {
            self.window_bounds = next;
            self.schedule_window_state_save(cx);
        }
        // Terminal elements measure their own content bounds before resizing the PTY.
        cx.notify();
    }

    fn select_project(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        let Some(workspace) = &mut self.workspace else {
            return;
        };
        let previous = workspace.active;
        if !workspace.select_project(index) {
            return;
        }
        self.selector_open = false;
        self.project_tabs_scroll.scroll_to_item(index);
        self.project_list_scroll.scroll_to_item(index);
        self.focus_active(window, cx);
        if previous != index
            && let Some(project) = self.active_project()
            && project.git.read(cx).status().is_some()
        {
            project.git.clone().update(cx, |git, cx| git.refresh(cx));
        }
        self.persist(window, cx);
        cx.notify();
    }

    fn cycle_project(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        let count = workspace.projects.len();
        if count <= 1 {
            return;
        }
        let next = if reverse {
            (workspace.active + count - 1) % count
        } else {
            (workspace.active + 1) % count
        };
        self.select_project(next, window, cx);
    }

    fn choose_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked()
            || self.picker_pending
            || self.prompt_pending
            || self.close_after_save
            || self.workspace.is_none()
        {
            return;
        }
        self.picker_pending = true;
        self.selector_open = false;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add project".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match picker.await {
                Ok(Ok(Some(paths))) => {
                    cx.background_executor()
                        .spawn(async move {
                            let Some(path) = paths.into_iter().next() else {
                                return Ok(None);
                            };
                            let path = std::fs::canonicalize(path).map_err(|_| ())?;
                            if !path.is_dir() {
                                return Err(());
                            }
                            Ok(Some(
                                crate::services::paths::without_windows_verbatim_prefix(&path),
                            ))
                        })
                        .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(()),
            };
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.picker_pending = false;
                    match result {
                        Ok(Some(path)) => {
                            if let Some(workspace) = &mut view.workspace {
                                let before = workspace.projects.len();
                                let index = workspace.insert_project(path);
                                let path = workspace.projects[index].path.clone();
                                if workspace.projects.len() > before {
                                    view.push_terminal(path, 1, 0, window, cx);
                                }
                                view.resize(window, cx);
                                view.focus_active(window, cx);
                                view.persist(window, cx);
                            }
                        }
                        Ok(None) => view.focus_active(window, cx),
                        Err(()) => view.notice = Some(
                            "The folder could not be opened. Choose an accessible project folder."
                                .into(),
                        ),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn prompt_confirm(
        &mut self,
        title: &str,
        detail: &str,
        buttons: [&str; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
        on_result: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.prompt_pending = true;
        let prompt = window.prompt(PromptLevel::Warning, title, Some(detail), &buttons, cx);
        cx.spawn_in(window, async move |view, cx| {
            let accepted = prompt.await == Ok(1);
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.prompt_pending = false;
                    on_result(view, accepted, window, cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn remove_project(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        let Some(workspace) = &self.workspace else {
            return;
        };
        if self.prompt_pending || workspace.projects.len() <= 1 {
            return;
        }
        let path = workspace.projects[index].path.clone();
        if self.projects[index].terminal.read(cx).has_dirty_files(cx)
            || self.projects[index].terminal.read(cx).has_saving_files(cx)
        {
            self.confirm_dirty_close(PendingClose::Project(path), window, cx);
            return;
        }
        let title = format!("Remove {}?", project_name(&path));
        let count = self.projects[index].terminal.read(cx).terminal_count();
        let detail = format!(
            "Its {count} terminal{} will close and its saved reminders will be removed. Files on disk stay in place.",
            if count == 1 { "" } else { "s" }
        );
        self.prompt_confirm(
            &title,
            &detail,
            ["Keep project", "Remove project"],
            window,
            cx,
            move |view, accepted, window, cx| {
                if accepted
                    && let Some(workspace) = &mut view.workspace
                    && let Some(index) = workspace
                        .projects
                        .iter()
                        .position(|project| project.path == path)
                    && workspace.remove_project(index)
                {
                    view.projects.remove(index);
                    view.focus_active(window, cx);
                    view.persist(window, cx);
                }
            },
        );
    }

    fn persist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revision += 1;
        if self.restore_warning.is_some() {
            return;
        }
        if self.close_after_save {
            self._save_debounce = None;
            self.start_save(window, cx);
            return;
        }
        if self.saving {
            return;
        }
        let target_revision = self.revision;
        self._save_debounce = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.revision == target_revision && view.saved_revision != target_revision {
                        view.start_save(window, cx);
                    }
                });
            });
        }));
    }

    fn start_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.restore_warning.is_some() {
            return;
        }
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        self._save_debounce = None;
        self.saving = true;
        self.save_failed = false;
        let revision = self.revision;
        let path = self.storage_path.clone();
        let window_state_to_save = self
            .close_after_save
            .then_some(Self::capture_window_bounds(window, self.window_bounds))
            .flatten()
            .filter(|_| !path.as_os_str().is_empty());
        let window_path = path.with_file_name("window-state.json");
        let save = cx.background_executor().spawn(async move {
            if let Some(state) = window_state_to_save {
                let _ = window_state::save(&window_path, state);
            }
            workspace.save_owned(&path)
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = save.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.saving = false;
                    match result {
                        Ok(()) => {
                            view.save_failed = false;
                            view.saved_revision = revision;
                            if view.revision != revision {
                                view.start_save(window, cx);
                            } else if view.close_after_save {
                                view.complete_window_close(window, cx);
                            }
                        }
                        Err(error) => {
                            eprintln!("Terminal layout save failed: {error}");
                            view.save_failed = true;
                            view.close_after_save = false;
                            view.update_restart_pending = false;
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.update_scheduling {
            return false;
        }
        if self.workspace.is_none() {
            return true;
        }
        if self.prompt_pending
            || self.picker_pending
            || self.close_after_save
            || self.pending_close.is_some()
        {
            return false;
        }
        self.discard_on_close = false;
        if self.projects.iter().any(|project| {
            project.terminal.read(cx).has_dirty_files(cx)
                || project.terminal.read(cx).has_saving_files(cx)
        }) {
            self.confirm_dirty_close(PendingClose::Window, window, cx);
            return false;
        }
        if self.restore_warning.is_some() || self.save_failed {
            self.prompt_confirm(
                "Close without saving this layout?",
                "Running shells and commands will stop. The previous saved layout will be kept.",
                ["Cancel", "Close without saving"],
                window,
                cx,
                |_, accepted, window, _| {
                    if accepted {
                        window.remove_window();
                    }
                },
            );
            return false;
        }
        let running = self
            .projects
            .iter()
            .any(|project| project.terminal.read(cx).has_running_sessions(cx));
        if !running {
            self.close_after_save = true;
            self.persist(window, cx);
            return false;
        }
        self.prompt_confirm(
            "Close all terminals?",
            "Running shells and commands will stop. Your project folders and terminal layout will be saved.",
            ["Cancel", "Close terminals"],
            window,
            cx,
            |view, accepted, window, cx| {
                if accepted {
                    view.close_after_save = true;
                    view.persist(window, cx);
                }
            },
        );
        false
    }

    fn replace_saved_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_pending || self.picker_pending || self.restore_warning.is_none() {
            return;
        }
        self.prompt_confirm(
            "Replace the saved layout?",
            "The saved layout could not be restored. Replace it with the projects and terminal tabs currently open?",
            ["Cancel", "Replace saved layout"],
            window,
            cx,
            |view, accepted, window, cx| {
                if accepted {
                    view.restore_warning = None;
                    view.persist(window, cx);
                }
            },
        );
    }

    fn toggle_checklist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        let Some(workspace) = &mut self.workspace else {
            return;
        };
        workspace.inspector_visible = !workspace.inspector_visible;
        if workspace.inspector_visible {
            if f32::from(window.viewport_size().width) < 720.0 {
                self.notice = Some("Widen the window to show reminders.".into());
            } else if let Some(project) = self.active_project() {
                project
                    .checklist
                    .update(cx, |list, cx| list.focus(window, cx));
            }
        } else {
            self.focus_active(window, cx);
        }
        self.persist(window, cx);
        cx.notify();
    }

    fn checklist_toggle(&self, enabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.workspace.as_ref().is_some_and(|w| w.inspector_visible);
        let open_tasks = self
            .active_project()
            .map_or(0, |project| project.checklist.read(cx).open_count());
        let action = if selected { "Hide" } else { "Show" };
        let shortcut = Keymap::global(cx).hint(Shortcut::ToggleChecklist);
        let tooltip = if open_tasks > 0 {
            format!("{action} reminders ({open_tasks} open) · {shortcut}")
        } else {
            format!("{action} reminders · {shortcut}")
        };
        div()
            .id("toggle-checklist")
            .group("toggle-checklist")
            .debug_selector(|| "toggle-checklist".into())
            .h_full()
            .min_w(px(chrome::WINDOW_CONTROL_WIDTH))
            .px(px(chrome::INSET))
            .pt(px(2.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .border_b_2()
            .border_color(if selected {
                theme::focus()
            } else {
                gpui::rgba(0)
            })
            .tooltip(text_tooltip(tooltip))
            .when(enabled, |b| {
                b.tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::panel_lift()))
                    .active(|s| s.bg(theme::selection()))
                    .focus_visible(|s| s.bg(theme::selection()))
                    .on_click(cx.listener(|view, _, window, cx| view.toggle_checklist(window, cx)))
            })
            .when(!enabled, |b| b.opacity(0.5))
            .child(
                svg()
                    .path("icons/checklist.svg")
                    .size(px(chrome::ICON_SIZE))
                    .flex_shrink_0()
                    .text_color(if selected {
                        theme::bone()
                    } else {
                        theme::ash()
                    })
                    .when(enabled && !selected, |icon| {
                        icon.group_hover("toggle-checklist", |style| {
                            style.text_color(theme::bone())
                        })
                    }),
            )
            .when(open_tasks > 0, |b| {
                b.child(
                    div()
                        .flex_shrink_0()
                        .font_family(theme::mono())
                        .text_size(px(chrome::DETAIL_TEXT_SIZE))
                        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                        .text_color(if selected {
                            theme::focus()
                        } else {
                            theme::ash()
                        })
                        .child(open_tasks.to_string()),
                )
            })
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        if let Some(workspace) = &mut self.workspace {
            workspace.sidebar_visible = !workspace.sidebar_visible;
            self.resize(window, cx);
            self.focus_active(window, cx);
            self.persist(window, cx);
        }
    }

    fn open_panel_item(
        &mut self,
        pane: &Entity<TerminalView>,
        event: &ProjectPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.interaction_locked() {
            return;
        }
        if matches!(event, ProjectPanelEvent::ToggleSidebar) {
            self.toggle_sidebar(window, cx);
            return;
        }
        if matches!(
            event,
            ProjectPanelEvent::FilesChanged
                | ProjectPanelEvent::BranchChanged
                | ProjectPanelEvent::WorktreeChanged
        ) {
            if let Some(project) = self
                .projects
                .iter()
                .find(|project| project.terminal.entity_id() == pane.entity_id())
            {
                if matches!(event, ProjectPanelEvent::FilesChanged) {
                    project.git.update(cx, |git, cx| git.refresh(cx));
                } else {
                    // GitPanel already refreshes itself on branch/worktree mutations.
                    project.files.update(cx, |files, cx| files.refresh(cx));
                    pane.update(cx, |pane, cx| pane.reload_clean_files(window, cx));
                }
            }
            return;
        }
        let active = self
            .active_terminal()
            .is_some_and(|active| active.entity_id() == pane.entity_id());
        let focus = window.focused(cx);
        pane.update(cx, |pane, cx| match event {
            ProjectPanelEvent::OpenFile(path) => pane.open_file(path.clone(), window, cx),
            ProjectPanelEvent::OpenDiff {
                file,
                content,
                activate,
            } => pane.open_diff(file.clone(), content.clone(), *activate, window, cx),
            ProjectPanelEvent::ToggleSidebar
            | ProjectPanelEvent::FilesChanged
            | ProjectPanelEvent::WorktreeChanged
            | ProjectPanelEvent::BranchChanged => {}
        });
        if (!active
            || matches!(event, ProjectPanelEvent::OpenDiff { file, .. } if file.commit.is_some()))
            && let Some(focus) = focus
        {
            window.focus(&focus);
        }
    }

    fn active_project(&self) -> Option<&ProjectTerminals> {
        self.workspace
            .as_ref()
            .and_then(|workspace| self.projects.get(workspace.active))
    }

    fn activate_sidebar(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.active_project() else {
            return;
        };
        match project.sidebar_tab {
            SidebarTab::Files => project
                .files
                .clone()
                .update(cx, |panel, cx| panel.activate(cx)),
            SidebarTab::Git => project
                .git
                .clone()
                .update(cx, |panel, cx| panel.activate(cx)),
            SidebarTab::Projects => {}
        }
    }

    fn focus_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.active_project() else {
            return;
        };
        match project.sidebar_tab {
            SidebarTab::Files => project
                .files
                .clone()
                .update(cx, |panel, cx| panel.focus(window, cx)),
            SidebarTab::Git => project
                .git
                .clone()
                .update(cx, |panel, cx| panel.focus(window, cx)),
            SidebarTab::Projects => window.focus(&self.sidebar_focus),
        }
    }

    /// Status bar Git shortcuts reveal a hidden sidebar before switching tabs.
    fn open_git_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_locked() {
            return;
        }
        if let Some(workspace) = &mut self.workspace
            && !workspace.sidebar_visible
        {
            workspace.sidebar_visible = true;
            self.resize(window, cx);
            self.persist(window, cx);
        }
        self.select_sidebar(SidebarTab::Git, window, cx);
    }

    fn select_sidebar(&mut self, tab: SidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = &self.workspace
            && let Some(project) = self.projects.get_mut(workspace.active)
        {
            project.sidebar_tab = tab;
        }
        self.focus_sidebar(window, cx);
        if tab == SidebarTab::Git
            && let Some(project) = self.active_project()
        {
            project.git.clone().update(cx, |git, cx| git.refresh(cx));
        }
        cx.notify();
    }

    /// Quiet live signals for a project: Git branch, dirty change count (when non-zero),
    /// counts of `(exited, failed)` terminals, and unfocused bell attention count.
    fn project_signals(
        &self,
        index: usize,
        cx: &gpui::App,
    ) -> (Option<String>, Option<usize>, (usize, usize), usize) {
        let Some(project) = self.projects.get(index) else {
            return (None, None, (0, 0), 0);
        };
        let git = project.git.read(cx);
        let branch = git.branch().map(ToOwned::to_owned);
        let changes = git.change_count().filter(|&count| count > 0);
        let terminal = project.terminal.read(cx);
        let stopped = terminal.stopped_terminal_counts(cx);
        let attention = terminal.attention_terminal_count(cx);
        (branch, changes, stopped, attention)
    }

    fn project_strip(&self, available: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (projects, active_index) = self.workspace.as_ref().map_or((&[][..], 0), |workspace| {
            (workspace.projects.as_slice(), workspace.active)
        });
        let can_remove = available && !self.picker_pending && projects.len() > 1;
        let tabs = projects
            .iter()
            .enumerate()
            .map(|(index, project)| {
                let active = index == active_index;
                let name = project_name(&project.path);
                let (branch, changes, (exited, failed), attention) =
                    self.project_signals(index, cx);
                let mut tooltip = project.path.to_string_lossy().into_owned();
                if let Some(branch) = &branch {
                    tooltip.push_str(&format!("\nBranch {branch}"));
                }
                if let Some(changes) = changes {
                    tooltip.push_str(&format!(
                        " · {changes} change{}",
                        if changes == 1 { "" } else { "s" }
                    ));
                }
                if attention > 0 {
                    tooltip.push_str(&format!(
                        "\n{attention} terminal{} waiting for attention",
                        if attention == 1 { "" } else { "s" }
                    ));
                }
                if failed > 0 {
                    tooltip.push_str(&format!(
                        "\n{failed} terminal{} failed",
                        if failed == 1 { "" } else { "s" }
                    ));
                } else if exited > 0 {
                    tooltip.push_str(&format!(
                        "\n{exited} terminal{} exited",
                        if exited == 1 { "" } else { "s" }
                    ));
                }
                let menu_owner = cx.weak_entity();
                let menu_path = project.path.clone();
                let tab = div()
                    .id(("project-tab", index))
                    .group("project-tab")
                    .debug_selector(move || format!("project-tab-{index}"))
                    .h_full()
                    .max_w(px(chrome::PROJECT_TAB_MAX_WIDTH))
                    .px(px(10.0))
                    .pt(px(2.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(chrome::SMALL_GAP))
                    .border_b_2()
                    .border_color(if active {
                        theme::focus()
                    } else {
                        gpui::rgba(0)
                    })
                    .font_family(chrome::CHROME_FONT)
                    .text_size(px(chrome::TITLEBAR_TEXT_SIZE))
                    .line_height(px(chrome::CHROME_LINE_HEIGHT))
                    .text_color(if active { theme::bone() } else { theme::ash() })
                    .tooltip(text_tooltip(tooltip))
                    .when(!available, |tab| tab.opacity(0.55))
                    .when(available, |tab| {
                        tab.tab_index(0)
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::panel_hover()))
                            .active(|style| style.bg(theme::selection()))
                            .focus_visible(|style| {
                                style.bg(theme::selection()).text_color(theme::bone())
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                // Re-clicking the current project switches nothing, but
                                // typing should still reach its terminal afterwards.
                                if active {
                                    view.focus_active(window, cx)
                                } else {
                                    view.select_project(index, window, cx)
                                }
                            }))
                    })
                    .map(|tab| {
                        if available {
                            tab.child(hover_label("project-tab", name).truncate())
                        } else {
                            tab.child(div().min_w_0().truncate().child(name))
                        }
                    })
                    .children(project_signal_badges(
                        changes,
                        if active { theme::focus() } else { theme::ash() },
                        attention,
                        exited,
                        failed,
                    ));
                div()
                    .id(("project-tab-wrap", index))
                    .h_full()
                    .flex_shrink_0()
                    .child(tab.context_menu(move |menu, _, _| {
                        project_menu(
                            menu,
                            menu_owner.clone(),
                            index,
                            menu_path.clone(),
                            can_remove,
                        )
                    }))
            })
            .collect::<Vec<_>>();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .child(
                div()
                    .id("project-tabs")
                    .track_scroll(&self.project_tabs_scroll)
                    .flex_initial()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .flex()
                    .items_center()
                    .children(tabs),
            )
            .child(
                div()
                    .relative()
                    .ml(px(4.0))
                    .flex_shrink_0()
                    .on_children_prepainted(cx.processor(
                        |view, bounds: Vec<Bounds<Pixels>>, _, _| {
                            view.selector_bounds = bounds.first().copied();
                        },
                    ))
                    .child(
                        div()
                            .id("project-selector")
                            .group("project-selector")
                            .debug_selector(|| "project-selector".into())
                            .track_focus(&self.selector_trigger_focus)
                            .size(px(chrome::TAB_LIST_BUTTON))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(if self.selector_open {
                                theme::edge_hard()
                            } else {
                                gpui::rgba(0)
                            })
                            .bg(if self.selector_open {
                                theme::selection()
                            } else {
                                gpui::rgba(0)
                            })
                            .tooltip(text_tooltip(format!(
                                "Switch or add project · {}",
                                Keymap::global(cx).hint(Shortcut::AddProject)
                            )))
                            .when(!available, |button| button.opacity(0.55))
                            .when(available, |button| {
                                button
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .hover(move |style| {
                                        style.bg(if self.selector_open {
                                            theme::selection()
                                        } else {
                                            theme::panel_hover()
                                        })
                                    })
                                    .active(|style| style.bg(theme::selection()))
                                    .focus_visible(|style| style.border_color(theme::focus()))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.selector_open = !view.selector_open;
                                        view.selector_selected = view
                                            .workspace
                                            .as_ref()
                                            .map_or(0, |workspace| workspace.active);
                                        if view.selector_open {
                                            view.selector_scroll
                                                .scroll_to_item(view.selector_selected);
                                            window.focus(&view.selector_focus);
                                        } else {
                                            window.focus(&view.selector_trigger_focus);
                                        }
                                        cx.notify();
                                    }))
                            })
                            .child(picker_chevron(self.selector_open, available)),
                    )
                    .when(self.selector_open, |wrapper| {
                        wrapper.child(picker_popup(self.project_selector(cx)))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(48.0))
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
    }

    fn titlebar(
        &self,
        sidebar_visible: bool,
        available: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .h(px(chrome::TITLEBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(theme::chrome())
            .border_b_1()
            .border_color(theme::edge())
            .child(
                div()
                    .flex_shrink_0()
                    .h_full()
                    .pl(px(chrome::TITLEBAR_INSET))
                    .pr(px(chrome::INSET))
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .line_height(px(31.0))
                    .font_family(chrome::HEADING_FONT)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(chrome::WORDMARK_SIZE))
                    .text_color(theme::focus())
                    .child("Zeod."),
            )
            .when(!sidebar_visible && !self.update_scheduling, |bar| {
                bar.child(sidebar_toggle(available, cx))
            })
            .when(!self.update_scheduling, |bar| {
                bar.child(
                    div()
                        .w(px(1.0))
                        .h(px(16.0))
                        .mr(px(4.0))
                        .flex_shrink_0()
                        .bg(theme::edge()),
                )
                .child(self.project_strip(available, cx))
                .child(self.checklist_toggle(available, cx))
            })
            .when(self.update_scheduling, |bar| {
                bar.child(
                    div()
                        .flex_1()
                        .h_full()
                        .window_control_area(WindowControlArea::Drag),
                )
            })
            .child(
                window_control(
                    "open-settings",
                    format!(
                        "Settings · {}",
                        Keymap::global(cx).hint(Shortcut::OpenSettings)
                    ),
                    "icons/cog.svg",
                    false,
                )
                .on_click(cx.listener(|view, _, window, cx| view.open_settings(window, cx))),
            )
            .child(
                window_control(
                    "window-minimize",
                    "Minimize window",
                    "icons/window-min.svg",
                    false,
                )
                // Native hit areas keep the Windows caption behavior; the
                // click handler remains the keyboard activation path.
                .window_control_area(WindowControlArea::Min)
                .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                window_control(
                    "window-maximize",
                    if window.is_maximized() {
                        "Restore window"
                    } else {
                        "Maximize window"
                    },
                    "icons/window-max.svg",
                    false,
                )
                // Reporting the maximize hit area enables Windows 11 snap layouts.
                .window_control_area(WindowControlArea::Max)
                .on_click(|_, window, _| window.zoom_window()),
            )
            .child(
                window_control(
                    "window-close",
                    "Close window",
                    "icons/window-close.svg",
                    true,
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    if view.request_close(window, cx) {
                        window.remove_window();
                    }
                })),
            )
    }

    fn update_footer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let status = match &self.update_state {
            UpdateState::Unavailable => {
                format!("Zeod {} · dev build", app_update::CURRENT_VERSION)
            }
            UpdateState::Checking => "Checking for updates…".to_owned(),
            UpdateState::Current => format!("Zeod {}", app_update::CURRENT_VERSION),
            UpdateState::Available(version) => format!("Update {version} available"),
            UpdateState::Downloading => "Preparing update…".to_owned(),
            UpdateState::Prepared(version) => format!("Update {version} ready"),
            UpdateState::Scheduling => "Starting update…".to_owned(),
            UpdateState::Error(_) => "Update check failed".to_owned(),
        };
        let owner = cx.weak_entity();
        let state = self.update_state.clone();
        div()
            .id("app-update-status")
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child({
                let actionable = matches!(
                    self.update_state,
                    UpdateState::Available(_) | UpdateState::Prepared(_) | UpdateState::Error(_)
                );
                let tooltip = match &self.update_state {
                    UpdateState::Current => "Zeod is up to date".to_owned(),
                    UpdateState::Available(_) => "Download, then restart to update".to_owned(),
                    UpdateState::Prepared(_) => "Restart to finish updating".to_owned(),
                    UpdateState::Error(detail) => {
                        format!("{detail}\nClick to check for updates again")
                    }
                    _ => status.clone(),
                };
                if actionable {
                    status_segment("update-message")
                        .min_w_0()
                        .text_color(if matches!(self.update_state, UpdateState::Error(_)) {
                            theme::error()
                        } else {
                            theme::focus()
                        })
                        .tooltip(text_tooltip(tooltip))
                        .on_click(cx.listener(|view, _, window, cx| match view.update_state {
                            UpdateState::Available(_) => view.prepare_and_restart(window, cx),
                            UpdateState::Prepared(_) => view.request_update_restart(window, cx),
                            UpdateState::Error(_) => view.check_for_updates(window, cx),
                            _ => {}
                        }))
                        .child(div().min_w_0().truncate().child(status))
                        .into_any_element()
                } else {
                    div()
                        .id("update-message")
                        .h(px(22.0))
                        .px(px(6.0))
                        .min_w_0()
                        .flex()
                        .items_center()
                        .tooltip(text_tooltip(tooltip))
                        .child(div().min_w_0().truncate().child(status))
                        .into_any_element()
                }
            })
            .child(
                div()
                    .id("status-menu-tip")
                    .tooltip(text_tooltip("Version and updates"))
                    .child(
                        Button::new("status-menu")
                            .ghost()
                            .size(px(24.0))
                            .p_0()
                            .child(overflow_icon())
                            .dropdown_menu(move |menu, _, _| {
                                let owner = owner.clone();
                                let settings_owner = owner.clone();
                                let menu = menu.item(
                                    menu_item(
                                        format!("Zeod {}", app_update::CURRENT_VERSION),
                                        None,
                                    )
                                    .disabled(true),
                                );
                                let menu = menu.item(menu_item("Settings…", None).on_click(
                                    move |_, window, cx| {
                                        let owner = settings_owner.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = owner.update(cx, |view, cx| {
                                                view.open_settings(window, cx)
                                            });
                                        });
                                    },
                                ));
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
                                menu.item(menu_item(label, None).disabled(!enabled).on_click(
                                    move |_, window, cx| {
                                        let owner = owner.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = owner.update(cx, |view, cx| {
                                                match view.update_state {
                                                    UpdateState::Available(_) => {
                                                        view.prepare_and_restart(window, cx)
                                                    }
                                                    UpdateState::Prepared(_) => {
                                                        view.request_update_restart(window, cx)
                                                    }
                                                    UpdateState::Current
                                                    | UpdateState::Error(_) => {
                                                        view.check_for_updates(window, cx)
                                                    }
                                                    _ => {}
                                                }
                                            });
                                        });
                                    },
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn sidebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self
            .active_project()
            .map_or(SidebarTab::Projects, |project| project.sidebar_tab);
        // A clean tree needs no badge; "Git 0" only adds noise.
        let changed = self
            .active_project()
            .and_then(|project| project.git.read(cx).change_count())
            .filter(|count| *count > 0);
        let content = match (tab, self.active_project()) {
            (SidebarTab::Files, Some(project)) => project.files.clone().into_any_element(),
            (SidebarTab::Git, Some(project)) => project.git.clone().into_any_element(),
            _ => self.projects_panel(window, cx).into_any_element(),
        };
        div()
            .w(px(self.sidebar_width))
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::floor())
            .border_r_1()
            .border_color(theme::edge())
            .child(
                div()
                    .h(px(chrome::SIDEBAR_NAV_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .px(px(12.0))
                    .bg(theme::floor())
                    .border_b_1()
                    .border_color(theme::edge())
                    .children(
                        [
                            (SidebarTab::Files, "Files"),
                            (SidebarTab::Projects, "Projects"),
                            (SidebarTab::Git, "Git"),
                        ]
                        .into_iter()
                        .map(|(item, label)| {
                            div()
                                .id(SharedString::from(format!("sidebar-{label}")))
                                .group("sidebar-tab")
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .pt(px(2.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(chrome::SMALL_GAP))
                                .border_b_2()
                                .border_color(if tab == item {
                                    theme::focus()
                                } else {
                                    gpui::rgba(0x00000000)
                                })
                                .text_size(px(12.0))
                                .text_color(if tab == item {
                                    theme::bone()
                                } else {
                                    theme::ash()
                                })
                                .tab_index(0)
                                .cursor_pointer()
                                .hover(|style| style.bg(theme::panel_hover()))
                                .focus_visible(|style| {
                                    style.bg(theme::selection()).border_color(theme::focus())
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.select_sidebar(item, window, cx)
                                }))
                                .child(
                                    svg()
                                        .path(match item {
                                            SidebarTab::Files => "icons/files.svg",
                                            SidebarTab::Projects => "icons/folder.svg",
                                            SidebarTab::Git => "icons/branch.svg",
                                        })
                                        .size(px(14.0))
                                        .text_color(if tab == item {
                                            theme::bone()
                                        } else {
                                            theme::ash()
                                        })
                                        .when(tab != item, |icon| {
                                            icon.group_hover("sidebar-tab", |style| {
                                                style.text_color(theme::bone())
                                            })
                                        }),
                                )
                                .child(hover_label("sidebar-tab", label))
                                .when(item == SidebarTab::Git, |item| {
                                    item.when_some(changed, |item, count| {
                                        item.child(
                                            div()
                                                .font_family(theme::mono())
                                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                                .text_color(theme::focus())
                                                .child(count.to_string()),
                                        )
                                    })
                                })
                        }),
                    ),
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

    fn project_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (projects, active_index) = self.workspace.as_ref().map_or((&[][..], 0), |workspace| {
            (workspace.projects.as_slice(), workspace.active)
        });
        let add_selected = self.selector_selected == projects.len();
        let rows = projects
            .iter()
            .enumerate()
            .map(|(index, project)| {
                let active = active_index == index;
                let (branch, changes, (exited, failed), attention) =
                    self.project_signals(index, cx);
                div()
                    .id(("choose-project", index))
                    .h(px(chrome::MENU_ROW_HEIGHT))
                    .px(px(chrome::COMPACT_GAP))
                    .flex()
                    .items_center()
                    .gap(px(chrome::COMPACT_GAP))
                    .rounded(px(chrome::CONTROL_RADIUS))
                    .border_1()
                    .border_color(if self.selector_selected == index {
                        theme::focus()
                    } else {
                        gpui::rgba(0)
                    })
                    .cursor_pointer()
                    .map(|row| {
                        if self.selector_selected == index {
                            row.bg(theme::selection())
                        } else {
                            row.hover(|style| style.bg(theme::panel_hover()))
                        }
                    })
                    .tooltip(text_tooltip(project.path.to_string_lossy().into_owned()))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_project(index, window, cx)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(project_name(&project.path)),
                    )
                    .when_some(branch, |row, branch| {
                        row.child(
                            div()
                                .max_w(px(84.0))
                                .flex_shrink_0()
                                .truncate()
                                .font_family(theme::mono())
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .text_color(theme::ash())
                                .child(branch),
                        )
                    })
                    .children(project_signal_badges(
                        changes,
                        theme::focus(),
                        attention,
                        exited,
                        failed,
                    ))
                    .child(
                        div()
                            .w(px(chrome::ICON_SIZE))
                            .flex_shrink_0()
                            .when(active, |mark| mark.child(check_mark())),
                    )
            })
            .collect::<Vec<_>>();
        div()
            .id("project-selector-menu")
            .track_focus(&self.selector_focus)
            .occlude()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let count = view
                    .workspace
                    .as_ref()
                    .map_or(0, |workspace| workspace.projects.len());
                match event.keystroke.key.as_str() {
                    "up" => view.selector_selected = (view.selector_selected + count) % (count + 1),
                    "down" => view.selector_selected = (view.selector_selected + 1) % (count + 1),
                    "tab" if !event.keystroke.modifiers.shift => {
                        view.selector_selected = (view.selector_selected + 1) % (count + 1);
                    }
                    "enter" | "space" => {
                        if view.selector_selected < count {
                            view.select_project(view.selector_selected, window, cx);
                        } else {
                            view.choose_project(window, cx);
                        }
                    }
                    "escape" => {
                        view.selector_open = false;
                        window.focus(&view.selector_trigger_focus);
                    }
                    _ => return,
                }
                view.selector_scroll.scroll_to_item(view.selector_selected);
                cx.stop_propagation();
                cx.notify();
            }))
            .debug_selector(|| "project-selector-menu".into())
            .w(px(300.0))
            .max_h(px(chrome::MENU_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.selector_scroll)
            .p(px(chrome::SMALL_GAP))
            .rounded(px(chrome::CONTROL_RADIUS))
            .font_family(chrome::CHROME_FONT)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(chrome::CONTROL_TEXT_SIZE))
            .line_height(px(chrome::CONTROL_LINE_HEIGHT))
            .text_color(theme::bone())
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge_hard())
            .on_mouse_down_out(
                cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                    if view
                        .selector_bounds
                        .is_some_and(|bounds| bounds.contains(&event.position))
                    {
                        return;
                    }
                    view.selector_open = false;
                    if view.selector_focus.is_focused(window) {
                        view.focus_active(window, cx);
                    }
                    cx.notify();
                }),
            )
            .children(rows)
            .child(
                div()
                    .mt(px(4.0))
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(theme::edge())
                    .child(
                        div()
                            .id("selector-add-project")
                            .h(px(chrome::MENU_ROW_HEIGHT))
                            .px(px(chrome::COMPACT_GAP))
                            .flex()
                            .items_center()
                            .gap(px(chrome::COMPACT_GAP))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(gpui::rgba(0))
                            .when(add_selected, |row| {
                                row.bg(theme::selection()).border_color(theme::focus())
                            })
                            .when(!self.picker_pending, |row| {
                                row.cursor_pointer()
                                    .when(!add_selected, |row| {
                                        row.hover(|style| style.bg(theme::panel_hover()))
                                    })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.choose_project(window, cx)
                                    }))
                            })
                            .when(self.picker_pending, |row| row.opacity(0.55))
                            .child(
                                svg()
                                    .path("icons/plus.svg")
                                    .size(px(14.0))
                                    .flex_shrink_0()
                                    .text_color(theme::ash()),
                            )
                            .child("Add project folder…"),
                    ),
            )
    }

    fn confirm_dirty_close(
        &mut self,
        intent: PendingClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.prompt_pending || self.pending_close.is_some() {
            return;
        }
        self.prompt_pending = true;
        let detail = if matches!(intent, PendingClose::Project(_)) {
            "Removing this project also removes its saved reminders and stops its terminals. Save changed files, discard their edits, or cancel."
        } else {
            "Closing also stops the affected terminals. Save all changed files, discard their edits, or cancel."
        };
        let prompt = window.prompt(
            PromptLevel::Warning,
            "Save changed files before closing?",
            Some(detail),
            &["Cancel", "Save all and close", "Discard changes and close"],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            let answer = prompt.await.unwrap_or(0);
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.prompt_pending = false;
                    match answer {
                        1 => {
                            view.pending_close = Some(intent.clone());
                            for pane in view.close_panes(&intent) {
                                pane.update(cx, |pane, cx| pane.save_all(window, cx));
                            }
                            view.continue_pending_close(window, cx);
                        }
                        2 => {
                            // A discard decision still waits for any already-running saves so
                            // restart never races an editor write.
                            view.discard_on_close = true;
                            view.pending_close = Some(intent);
                            view.continue_pending_close(window, cx);
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn close_panes(&self, intent: &PendingClose) -> Vec<Entity<TerminalView>> {
        match intent {
            PendingClose::Window | PendingClose::UpdateRestart => self
                .projects
                .iter()
                .map(|project| project.terminal.clone())
                .collect(),
            PendingClose::Project(path) => self
                .workspace
                .as_ref()
                .and_then(|workspace| {
                    workspace
                        .projects
                        .iter()
                        .position(|project| &project.path == path)
                })
                .and_then(|index| self.projects.get(index))
                .map(|project| vec![project.terminal.clone()])
                .unwrap_or_default(),
        }
    }

    fn on_content_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_after_save {
            self.close_after_save = false;
            self.update_restart_pending = false;
            self.discard_on_close = false;
            self.notice =
                Some("Files changed while closing. Review the changes and close again.".into());
        }
        self.continue_pending_close(window, cx);
    }

    fn complete_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_scheduling || self.saving || self.revision != self.saved_revision {
            return;
        }
        if self.appearance_saving || self.preferences.saving || self.preferences.any_dirty() {
            return;
        }
        if !self.discard_on_close
            && self.projects.iter().any(|project| {
                project.terminal.read(cx).has_dirty_files(cx)
                    || project.terminal.read(cx).has_saving_files(cx)
            })
        {
            self.close_after_save = false;
            self.update_restart_pending = false;
            self.notice = Some(
                "Files changed while closing. Save them or close again to review the changes."
                    .into(),
            );
            cx.notify();
            return;
        }
        if self.update_restart_pending {
            self.schedule_prepared_update(window, cx);
        } else {
            window.remove_window();
        }
    }

    fn continue_pending_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(intent) = self.pending_close.clone() else {
            return;
        };
        let panes = self.close_panes(&intent);
        if panes.iter().any(|pane| pane.read(cx).has_saving_files(cx)) {
            return;
        }
        self.pending_close = None;
        if !self.discard_on_close
            && let Some(pane) = panes
                .iter()
                .find(|pane| pane.read(cx).has_dirty_files(cx))
                .cloned()
        {
            if let Some(index) = self
                .projects
                .iter()
                .position(|project| project.terminal.entity_id() == pane.entity_id())
            {
                self.select_project(index, window, cx);
            }
            self.notice =
                Some("Some files could not be saved. Resolve their errors before closing.".into());
            pane.update(cx, |pane, cx| pane.focus_dirty_file(window, cx));
            return;
        }
        self.finish_close_intent(intent, window, cx);
    }

    fn finish_close_intent(
        &mut self,
        intent: PendingClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match intent {
            PendingClose::Window => {
                if self.restore_warning.is_some() || self.save_failed {
                    window.remove_window();
                } else {
                    self.close_after_save = true;
                    self.persist(window, cx);
                }
            }
            PendingClose::Project(path) => {
                self.discard_on_close = false;
                if let Some(workspace) = &mut self.workspace
                    && let Some(index) = workspace
                        .projects
                        .iter()
                        .position(|project| project.path == path)
                    && workspace.remove_project(index)
                {
                    self.projects.remove(index);
                    self.focus_active(window, cx);
                    self.persist(window, cx);
                }
            }
            PendingClose::UpdateRestart => {
                if self.restore_warning.is_some() || self.save_failed {
                    self.notice = Some(
                        "Zeod needs to save the latest layout before restarting. Resolve the layout warning and try again."
                            .into(),
                    );
                    self.discard_on_close = false;
                    return;
                }
                let running = self
                    .projects
                    .iter()
                    .any(|project| project.terminal.read(cx).has_running_sessions(cx));
                if !running {
                    self.begin_update_persistence(window, cx);
                    return;
                }
                self.prompt_confirm(
                    "Restart Zeod to install the update?",
                    "Running shells and commands will stop after the latest workspace layout is saved.",
                    ["Cancel", "Restart to update"],
                    window,
                    cx,
                    |view, accepted, window, cx| {
                        if accepted {
                            view.begin_update_persistence(window, cx);
                        } else {
                            view.discard_on_close = false;
                        }
                    },
                );
            }
        }
    }

    fn projects_panel(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        // The list itself holds focus during arrow-key navigation.
        let list_focused = self.sidebar_focus.is_focused(window) && keyboard_in_use();
        let available = self.workspace.is_some()
            && !self.prompt_pending
            && !self.close_after_save
            && !self.interaction_locked();
        let can_add = available && !self.picker_pending;
        let project_count = self
            .workspace
            .as_ref()
            .map_or(0, |workspace| workspace.projects.len());
        let can_remove = available && !self.picker_pending && project_count > 1;
        if let Some(workspace) = &self.workspace {
            for (index, project) in workspace.projects.iter().enumerate() {
                if !self.project_query.is_empty()
                    && !project
                        .path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&self.project_query)
                {
                    continue;
                }
                let selected = workspace.active == index;
                let count = self
                    .projects
                    .get(index)
                    .map_or(0, |project| project.terminal.read(cx).terminal_count());
                let (branch, changes, (exited, failed), attention) =
                    self.project_signals(index, cx);
                let mut detail_parts = Vec::with_capacity(3);
                if let Some(branch) = branch {
                    detail_parts.push(branch);
                }
                detail_parts.push(format!(
                    "{count} terminal{}",
                    if count == 1 { "" } else { "s" }
                ));
                if let Some(kind) = self
                    .projects
                    .get(index)
                    .and_then(|project| project.project_kind)
                {
                    detail_parts.push(kind.to_owned());
                }
                let detail = detail_parts.join(" · ");
                let menu_owner = cx.weak_entity();
                let menu_path = project.path.clone();
                let row = div()
                    .id(("project", index))
                    .group("project-row")
                    .debug_selector(move || format!("project-row-{index}"))
                    .tab_index(0)
                    .relative()
                    .h(px(chrome::ROW_HEIGHT))
                    .pl(px(chrome::INSET))
                    .pr(px(chrome::SMALL_GAP))
                    .flex()
                    .items_center()
                    .gap(px(chrome::GAP))
                    .border_1()
                    .border_color(if selected && list_focused {
                        theme::focus()
                    } else {
                        gpui::rgba(0)
                    })
                    .rounded(px(chrome::CONTROL_RADIUS))
                    .bg(if selected {
                        theme::selection()
                    } else {
                        theme::floor()
                    })
                    .cursor_pointer()
                    .hover(move |style| {
                        style.bg(if selected {
                            theme::selection()
                        } else {
                            theme::panel_hover()
                        })
                    })
                    .active(|style| style.bg(theme::selection()))
                    .focus_visible(|style| style.border_color(theme::focus()))
                    .tooltip(text_tooltip(project.path.to_string_lossy().into_owned()))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_project(index, window, cx)
                    }))
                    .when(selected, |row| row.child(focus_bar()))
                    .child(
                        svg()
                            .path("icons/folder.svg")
                            .size(px(chrome::ICON_SIZE))
                            .flex_shrink_0()
                            .text_color(if selected {
                                theme::bone()
                            } else {
                                theme::ash()
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(chrome::ROW_DETAIL_GAP))
                            .child(
                                div()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_weight(if selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(project_name(&project.path)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                    .font_family(chrome::CHROME_FONT)
                                    .font_weight(FontWeight::NORMAL)
                                    .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                                    .text_color(theme::ash())
                                    .child(detail),
                            ),
                    )
                    .children(project_signal_badges(
                        changes,
                        theme::focus(),
                        attention,
                        exited,
                        failed,
                    ))
                    .child({
                        let owner = cx.weak_entity();
                        let path = project.path.clone();
                        // Keep row overflow actions quiet until hover or selection.
                        div()
                            .id(("project-actions-tip", index))
                            .flex_shrink_0()
                            .when(!selected, |slot| slot.invisible())
                            .group_hover("project-row", |slot| slot.visible())
                            .tooltip(text_tooltip("Project actions"))
                            .child(
                                Button::new(("project-actions", index))
                                    .ghost()
                                    .size(px(28.0))
                                    .p_0()
                                    .child(overflow_icon())
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .dropdown_menu(move |menu, _, _| {
                                        project_menu(
                                            menu,
                                            owner.clone(),
                                            index,
                                            path.clone(),
                                            can_remove,
                                        )
                                    }),
                            )
                    });
                // Wrap each row so its context menu keeps per-row element state.
                rows.push(div().id(("project-row", index)).child(row.context_menu(
                    move |menu, _, _| {
                        project_menu(
                            menu,
                            menu_owner.clone(),
                            index,
                            menu_path.clone(),
                            can_remove,
                        )
                    },
                )));
            }
        }
        div()
            .id("project-sidebar")
            .track_focus(&self.sidebar_focus)
            .tab_index(0)
            .w_full()
            .h_full()
            .min_h_0()
            .bg(theme::floor())
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !view.sidebar_focus.is_focused(window) {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "down" => {
                        view.cycle_project(false, window, cx);
                        view.focus_sidebar(window, cx);
                    }
                    "up" => {
                        view.cycle_project(true, window, cx);
                        view.focus_sidebar(window, cx);
                    }
                    "enter" if view.sidebar_focus.is_focused(window) => {
                        view.focus_active(window, cx)
                    }
                    "delete" => {
                        if let Some(active) = view.workspace.as_ref().map(|w| w.active) {
                            view.remove_project(active, window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when_some(self.project_filter.as_ref(), |panel, input| {
                panel.child(super::project_panels::filter_field(input, 12.0, 8.0))
            })
            .child(
                div()
                    .id("project-list")
                    .track_scroll(&self.project_list_scroll)
                    .flex_1()
                    .min_h_0()
                    .py(px(chrome::SMALL_GAP))
                    .px(px(8.0))
                    .gap(px(4.0))
                    .flex()
                    .flex_col()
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
                div()
                    .px(px(12.0))
                    .py(px(12.0))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme::edge())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        action_button(
                            "add-project",
                            if self.picker_pending {
                                "Opening…"
                            } else {
                                "Add project…"
                            },
                            can_add,
                        )
                        .group("add-project")
                        .w_full()
                        .justify_center()
                        .bg(theme::panel_hover())
                        .tooltip(text_tooltip(format!(
                            "Open a folder as a project · {}",
                            Keymap::global(cx).hint(Shortcut::AddProject)
                        )))
                        .child(
                            svg()
                                .path("icons/plus.svg")
                                .size(px(chrome::ICON_SIZE))
                                .text_color(theme::ash())
                                .when(can_add, |icon| {
                                    icon.group_hover("add-project", |style| {
                                        style.text_color(theme::bone())
                                    })
                                }),
                        )
                        .when(can_add, |button| {
                            button.on_click(cx.listener(Self::choose_project_click))
                        }),
                    ),
            )
    }

    fn choose_project_click(
        &mut self,
        _: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_project(window, cx);
    }
}

/// Shared by the row's ⋯ button and its right-click menu.
fn project_menu(
    menu: PopupMenu,
    owner: gpui::WeakEntity<TerminalManager>,
    index: usize,
    path: PathBuf,
    can_remove: bool,
) -> PopupMenu {
    let open_owner = owner.clone();
    let terminal_owner = owner.clone();
    let reveal_path = path.clone();
    menu.item(
        menu_item("Open project", None).on_click(move |_, window, cx| {
            let owner = open_owner.clone();
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |view, cx| view.select_project(index, window, cx));
            });
        }),
    )
    .item(
        menu_item("New terminal", None).on_click(move |_, window, cx| {
            let owner = terminal_owner.clone();
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |view, cx| {
                    if view.interaction_locked() {
                        return;
                    }
                    view.select_project(index, window, cx);
                    if let Some(terminal) = view.active_terminal() {
                        terminal.update(cx, |terminal, cx| terminal.add_tab(window, cx));
                    }
                });
            });
        }),
    )
    .separator()
    .item(
        menu_item("Reveal in File Explorer", None)
            .on_click(move |_, _, cx| cx.reveal_path(&reveal_path)),
    )
    .item(menu_item("Copy path", None).on_click(move |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            path.to_string_lossy().into_owned(),
        ))
    }))
    .separator()
    .item(
        menu_item("Remove from Zeod…", None)
            .disabled(!can_remove)
            .on_click(move |_, window, cx| {
                let owner = owner.clone();
                window.defer(cx, move |window, cx| {
                    let _ = owner.update(cx, |view, cx| view.remove_project(index, window, cx));
                });
            }),
    )
}

fn project_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Accent diamond for an unfocused terminal that rang the bell; distinct in shape from stopped dots.
pub(super) fn attention_mark() -> impl IntoElement {
    svg()
        .path("icons/agent-diamond.svg")
        .size(px(10.0))
        .flex_shrink_0()
        .text_color(theme::focus())
}

/// Filled dot for a failed terminal, hollow ring for an exited one: differs by shape as well as color.
fn stopped_shell_mark(failed: bool) -> impl IntoElement {
    div()
        .size(px(6.0))
        .flex_shrink_0()
        .rounded_full()
        .when(failed, |dot| dot.bg(theme::error()))
        .when(!failed, |dot| {
            dot.border_1().border_color(theme::modified())
        })
}

fn project_signal_badges(
    changes: Option<usize>,
    change_color: gpui::Rgba,
    attention: usize,
    exited: usize,
    failed: usize,
) -> Vec<gpui::AnyElement> {
    let mut badges = Vec::with_capacity(3);
    if let Some(changes) = changes {
        badges.push(
            div()
                .flex_shrink_0()
                .font_family(theme::mono())
                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                .text_color(change_color)
                .child(changes.to_string())
                .into_any_element(),
        );
    }
    if attention > 0 {
        badges.push(attention_mark().into_any_element());
    }
    if failed > 0 || exited > 0 {
        badges.push(stopped_shell_mark(failed > 0).into_any_element());
    }
    badges
}

fn picker_chevron(open: bool, enabled: bool) -> impl IntoElement {
    svg()
        .path(if open {
            "icons/chevron-up.svg"
        } else {
            "icons/chevron-down.svg"
        })
        .size(px(chrome::CONTROL_INSET))
        .flex_shrink_0()
        .text_color(if open { theme::bone() } else { theme::ash() })
        .when(enabled && !open, |icon| {
            icon.group_hover("project-selector", |style| style.text_color(theme::bone()))
        })
}

fn picker_popup(menu: impl IntoElement) -> impl IntoElement {
    // A separate absolute sibling keeps the popup out of trigger sizing and click bubbling.
    div()
        .absolute()
        .top(px(chrome::TAB_LIST_BUTTON + chrome::MENU_GAP))
        .left_0()
        .child(deferred(anchored().snap_to_window().child(menu)).with_priority(1))
}

/// Status bar item that acts on click; keyboard-reachable with a visible focus state.
fn status_segment(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group(id)
        .h(px(22.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(chrome::COMPACT_GAP))
        .rounded(px(chrome::CONTROL_RADIUS))
        .tab_index(0)
        .cursor_pointer()
        .hover(|style| style.bg(theme::panel_hover()))
        .focus_visible(|style| style.bg(theme::selection()).text_color(theme::bone()))
}

fn sidebar_toggle(enabled: bool, cx: &mut Context<TerminalManager>) -> impl IntoElement {
    div()
        .id("toggle-projects")
        .group("toggle-projects")
        .size(px(chrome::TAB_LIST_BUTTON))
        .mr(px(4.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(gpui::rgba(0x00000000))
        .tooltip(text_tooltip(format!(
            "Toggle project sidebar · {}",
            Keymap::global(cx).hint(Shortcut::ToggleProjects)
        )))
        .when(enabled, |control| {
            control
                .tab_index(0)
                .cursor_pointer()
                .hover(|style| style.bg(theme::panel_hover()))
                .active(|style| style.bg(theme::selection()))
                .focus_visible(|style| style.border_color(theme::focus()))
                .on_click(cx.listener(|view, _, window, cx| view.toggle_sidebar(window, cx)))
        })
        .child(
            svg()
                .path("icons/sidebar.svg")
                .size(px(chrome::ICON_SIZE))
                .text_color(theme::ash())
                .when(enabled, |icon| {
                    icon.group_hover("toggle-projects", |style| style.text_color(theme::bone()))
                }),
        )
}

fn window_control(
    id: &'static str,
    label: impl Into<SharedString>,
    icon: &'static str,
    close: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group(id)
        .w(px(chrome::WINDOW_CONTROL_WIDTH))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(gpui::rgba(0x00000000))
        .text_color(theme::ash())
        .tab_index(0)
        .cursor_pointer()
        .tooltip(text_tooltip(label))
        .hover(move |style| {
            style.bg(if close {
                theme::error()
            } else {
                theme::panel_lift()
            })
        })
        .active(move |style| {
            if close {
                style.bg(theme::error()).opacity(0.82)
            } else {
                style.bg(theme::selection())
            }
        })
        .focus_visible(|style| style.border_color(theme::focus()).text_color(theme::bone()))
        // GPUI 0.2.2 SVG painting requires an explicit color on the SVG itself.
        .child(
            svg()
                .path(icon)
                .size(px(chrome::ICON_SIZE))
                .text_color(theme::ash())
                .group_hover(id, move |style| {
                    style.text_color(if close {
                        theme::on_accent()
                    } else {
                        theme::bone()
                    })
                }),
        )
}

fn overflow_icon() -> impl IntoElement {
    svg()
        .path("icons/overflow.svg")
        .size(px(chrome::ICON_SIZE))
        .text_color(theme::ash())
}

impl Render for TerminalManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = f32::from(window.viewport_size().width);
        // Files, Projects, and Git share one sidebar width so switching tabs
        // does not jump the workbench layout.
        let default_width = if viewport <= 1100.0 {
            chrome::SIDEBAR_MIN
        } else {
            chrome::SIDEBAR_WIDTH
        };
        self.sidebar_width = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.sidebar_width)
            .map_or(default_width, f32::from)
            .clamp(
                chrome::SIDEBAR_MIN,
                chrome::SIDEBAR_MAX.min((viewport - 380.0).max(chrome::SIDEBAR_MIN)),
            );
        let inspector_visible = self.workspace.as_ref().is_some_and(|w| w.inspector_visible)
            && viewport >= 720.0
            && !self.update_scheduling;
        let inspector_width = chrome::CHECKLIST_WIDTH.min((viewport - 480.0).max(240.0));
        let sidebar_visible = self.workspace.as_ref().is_some_and(|w| w.sidebar_visible)
            && (!inspector_visible || viewport >= self.sidebar_width + inspector_width + 480.0);
        let terminal = self.active_terminal();
        let available = self.workspace.is_some()
            && !self.prompt_pending
            && !self.close_after_save
            && !self.interaction_locked();
        let branch = self
            .active_project()
            .and_then(|project| project.git.read(cx).branch())
            .unwrap_or("—")
            .to_owned();
        let changed = self
            .active_project()
            .and_then(|project| project.git.read(cx).change_count());
        let sync = self
            .active_project()
            .and_then(|project| project.git.read(cx).sync_counts());
        let line_stats = self
            .active_project()
            .and_then(|project| project.git.read(cx).status())
            .and_then(crate::services::project_git::GitStatus::line_stats);
        let terminal_count = terminal
            .as_ref()
            .map_or(0, |terminal| terminal.read(cx).terminal_count());
        let warning = self
            .restore_warning
            .clone()
            .or_else(|| {
                self.save_failed.then(|| {
                    "Layout and checklist changes could not be saved. Check storage access and choose Retry save.".into()
                })
            })
            .or_else(|| self.notice.clone());
        let status_changes = changed.filter(|count| *count > 0).map(|count| {
            status_segment("status-changes")
                .debug_selector(|| "status-changes".into())
                .flex_shrink_0()
                .tooltip(text_tooltip(match line_stats {
                    Some(stats) => format!(
                        "+{} additions · −{} deletions · Open Git",
                        stats.additions, stats.deletions
                    ),
                    None => "Open Git".to_owned(),
                }))
                .on_click(cx.listener(|view, _, window, cx| view.open_git_sidebar(window, cx)))
                .child(hover_label(
                    "status-changes",
                    format!("{count} change{}", if count == 1 { "" } else { "s" }),
                ))
        });
        let (sidebar_changes, main_changes) = if sidebar_visible {
            (status_changes, None)
        } else {
            (None, status_changes)
        };
        let update_footer = self.update_footer(cx);
        // Saved is the normal state, so only transitional or failed states are shown.
        let save_status = if self.workspace.is_none() {
            Some("Loading layout…")
        } else if self.restore_warning.is_some() || self.save_failed {
            None
        } else if self.saving {
            Some("Saving layout…")
        } else if self.revision != self.saved_revision {
            Some("Unsaved layout")
        } else {
            None
        };
        div()
            .id("terminal-manager")
            .key_context("TerminalManager")
            .track_focus(&self.focus_handle)
            .tab_group()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::canvas())
            .text_color(theme::bone())
            .font_family(chrome::CHROME_FONT)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(chrome::CHROME_TEXT_SIZE))
            .line_height(px(chrome::CHROME_LINE_HEIGHT))
            .child(watch_pointer())
            .on_mouse_move(
                cx.listener(|view, event: &gpui::MouseMoveEvent, window, cx| {
                    if view.resizing_sidebar {
                        if event.pressed_button != Some(gpui::MouseButton::Left) {
                            view.resizing_sidebar = false;
                            view.persist(window, cx);
                            cx.notify();
                            return;
                        }
                        if let Some(workspace) = &mut view.workspace {
                            workspace.sidebar_width = Some(
                                f32::from(event.position.x)
                                    .clamp(chrome::SIDEBAR_MIN, chrome::SIDEBAR_MAX)
                                    as u16,
                            );
                        }
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if view.resizing_sidebar {
                        view.resizing_sidebar = false;
                        view.persist(window, cx);
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if view.interaction_locked() {
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "escape" && view.selector_open {
                    view.selector_open = false;
                    window.focus(&view.selector_trigger_focus);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                let modifiers = event.keystroke.modifiers;
                // Shift+Tab belongs to the terminal, so Shift+F6 is the reverse-focus chord.
                if event.keystroke.key == "tab"
                    && !modifiers.shift
                    && !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                {
                    window.focus_next();
                    cx.stop_propagation();
                } else if event.keystroke.key == "f6"
                    && modifiers.shift
                    && !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                {
                    window.focus_prev();
                    cx.stop_propagation();
                }
            }))
            .on_action(
                cx.listener(|view, _: &AddProject, window, cx| view.choose_project(window, cx)),
            )
            .on_action(cx.listener(|view, _: &NewTerminal, window, cx| {
                if !view.interaction_locked()
                    && let Some(terminal) = view.active_terminal()
                {
                    terminal.update(cx, |terminal, cx| terminal.add_tab(window, cx));
                }
            }))
            .on_action(cx.listener(|view, _: &CloseTerminal, window, cx| {
                if !view.interaction_locked()
                    && let Some(terminal) = view.active_terminal()
                {
                    terminal.update(cx, |terminal, cx| terminal.close_active_tab(window, cx));
                }
            }))
            .on_action(cx.listener(|view, _: &NextTerminal, window, cx| {
                if !view.interaction_locked()
                    && let Some(terminal) = view.active_terminal()
                {
                    terminal.update(cx, |terminal, cx| terminal.cycle_tab(false, window, cx));
                }
            }))
            .on_action(cx.listener(|view, _: &PreviousTerminal, window, cx| {
                if !view.interaction_locked()
                    && let Some(terminal) = view.active_terminal()
                {
                    terminal.update(cx, |terminal, cx| terminal.cycle_tab(true, window, cx));
                }
            }))
            .on_action(cx.listener(|view, _: &NextProject, window, cx| {
                view.cycle_project(false, window, cx)
            }))
            .on_action(cx.listener(|view, _: &PreviousProject, window, cx| {
                view.cycle_project(true, window, cx)
            }))
            .on_action(
                cx.listener(|view, _: &ToggleProjects, window, cx| view.toggle_sidebar(window, cx)),
            )
            .on_action(cx.listener(|view, _: &ToggleChecklist, window, cx| {
                view.toggle_checklist(window, cx)
            }))
            .on_action(
                cx.listener(|view, _: &OpenSettings, window, cx| view.open_settings(window, cx)),
            )
            .on_action(cx.listener(|view, _: &FocusProjects, window, cx| {
                if !view.interaction_locked()
                    && let Some(workspace) = &mut view.workspace
                {
                    workspace.sidebar_visible = true;
                    view.resize(window, cx);
                    view.persist(window, cx);
                    view.focus_sidebar(window, cx);
                }
            }))
            .child(self.titlebar(sidebar_visible, available, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .when(sidebar_visible && !self.update_scheduling, |body| {
                        body.child(
                            div()
                                .relative()
                                .h_full()
                                .flex_shrink_0()
                                .child(self.sidebar(window, cx))
                                .child(
                                    div()
                                        .id("sidebar-resize")
                                        .absolute()
                                        .right(px(-3.0))
                                        .top_0()
                                        .bottom_0()
                                        .w(px(6.0))
                                        .cursor(gpui::CursorStyle::ResizeLeftRight)
                                        .tab_index(0)
                                        .tooltip(text_tooltip(
                                            "Resize sidebar · Left/Right arrows · Home to reset",
                                        ))
                                        .focus_visible(|style| style.bg(theme::edge_hard()))
                                        .on_mouse_down(
                                            gpui::MouseButton::Left,
                                            cx.listener(|view, _, _, cx| {
                                                view.resizing_sidebar = true;
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .on_key_down(cx.listener(
                                            |view, event: &KeyDownEvent, window, cx| {
                                                let next = match event.keystroke.key.as_str() {
                                                    "left" => Some(
                                                        (view.sidebar_width - 16.0)
                                                            .max(chrome::SIDEBAR_MIN)
                                                            as u16,
                                                    ),
                                                    "right" => Some(
                                                        (view.sidebar_width + 16.0)
                                                            .min(chrome::SIDEBAR_MAX)
                                                            as u16,
                                                    ),
                                                    "home" => None,
                                                    _ => return,
                                                };
                                                if let Some(workspace) = &mut view.workspace {
                                                    workspace.sidebar_width = next;
                                                }
                                                view.persist(window, cx);
                                                cx.stop_propagation();
                                                cx.notify();
                                            },
                                        )),
                                ),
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
                            .when(!self.update_scheduling, |body| {
                                body.when_some(terminal, |body, terminal| body.child(terminal))
                            })
                            .when(self.update_scheduling, |body| {
                                body.flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(theme::ash())
                                    .child("Starting the update…")
                            })
                            .when(
                                self.workspace.is_none() && !self.update_scheduling,
                                |body| {
                                    body.flex()
                                        .flex_col()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(chrome::GAP))
                                        .child(
                                            svg()
                                                .path("icons/terminal.svg")
                                                .size(px(chrome::ICON_SIZE))
                                                .text_color(theme::ash()),
                                        )
                                        .child(
                                            div()
                                                .text_color(theme::ash())
                                                .child("Opening projects…"),
                                        )
                                },
                            ),
                    )
                    .when(inspector_visible, |body| {
                        body.when_some(
                            self.active_project().map(|p| p.checklist.clone()),
                            |body, checklist| {
                                body.child(
                                    div()
                                        .w(px(inspector_width))
                                        .flex_shrink_0()
                                        .h_full()
                                        .min_h_0()
                                        .child(checklist),
                                )
                            },
                        )
                    }),
            )
            .when_some(warning, |workbench, warning| {
                workbench.child(
                    div()
                        .flex_shrink_0()
                        .px(px(chrome::INSET))
                        .py(px(chrome::CONTROL_INSET))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(chrome::GAP))
                        .bg(theme::error_wash())
                        .border_t_1()
                        .border_color(theme::edge_hard())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(chrome::SIDEBAR_WIDTH))
                                .whitespace_normal()
                                .child(warning),
                        )
                        .when(self.restore_warning.is_some(), |banner| {
                            banner.child(
                                action_button(
                                    "replace-layout",
                                    "Replace saved layout",
                                    available && !self.picker_pending,
                                )
                                .when(
                                    available && !self.picker_pending,
                                    |button| {
                                        button.on_click(cx.listener(|view, _, window, cx| {
                                            view.replace_saved_layout(window, cx)
                                        }))
                                    },
                                ),
                            )
                        })
                        .when(
                            self.save_failed && self.restore_warning.is_none(),
                            |banner| {
                                banner.child(
                                    action_button(
                                        "retry-save",
                                        "Retry save",
                                        available && !self.saving,
                                    )
                                    .when(
                                        available && !self.saving,
                                        |button| {
                                            button.on_click(cx.listener(|view, _, window, cx| {
                                                view.persist(window, cx)
                                            }))
                                        },
                                    ),
                                )
                            },
                        )
                        .when(
                            self.restore_warning.is_none() && !self.save_failed,
                            |banner| {
                                banner.child(
                                    action_button("dismiss-notice", "Dismiss", true).on_click(
                                        cx.listener(|view, _, _, cx| {
                                            view.notice = None;
                                            cx.notify();
                                        }),
                                    ),
                                )
                            },
                        ),
                )
            })
            .child(
                div()
                    .id("workspace-status")
                    .h(px(chrome::FOOTER_HEIGHT))
                    .min_w_0()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .bg(theme::chrome())
                    .border_t_1()
                    .border_color(theme::edge())
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                    .text_color(theme::ash())
                    .child(
                        div()
                            .w(px(if sidebar_visible {
                                self.sidebar_width
                            } else {
                                chrome::COLLAPSED_BRAND_WIDTH
                            }))
                            .flex_shrink_0()
                            .h_full()
                            .border_r_1()
                            .border_color(theme::edge())
                            .px(px(chrome::SIDEBAR_INSET))
                            .flex()
                            .items_center()
                            .gap(px(chrome::COMPACT_GAP))
                            .child(
                                status_segment("status-branch")
                                    .min_w_0()
                                    .tooltip(text_tooltip(format!("Branch {branch} · Open Git")))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.open_git_sidebar(window, cx)
                                    }))
                                    .child(
                                        svg()
                                            .path("icons/branch.svg")
                                            .size(px(12.0))
                                            .flex_shrink_0()
                                            .text_color(theme::ash())
                                            .group_hover("status-branch", |style| {
                                                style.text_color(theme::bone())
                                            }),
                                    )
                                    .child(
                                        hover_label("status-branch", branch)
                                            .truncate()
                                            .font_family(theme::mono()),
                                    )
                                    .when_some(
                                        sync.filter(|(ahead, behind)| *ahead + *behind > 0),
                                        |segment, (ahead, behind)| {
                                            let counts = [("↑", ahead), ("↓", behind)]
                                                .into_iter()
                                                .filter(|(_, count)| *count > 0)
                                                .map(|(arrow, count)| format!("{arrow}{count}"))
                                                .collect::<Vec<_>>()
                                                .join(" ");
                                            segment.child(
                                                hover_label("status-branch", counts)
                                                    .flex_shrink_0()
                                                    .font_family(theme::mono()),
                                            )
                                        },
                                    ),
                            )
                            .child(div().flex_1())
                            .when_some(sidebar_changes, |footer, badge| footer.child(badge)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(chrome::TOOLBAR_INSET))
                            .flex()
                            .items_center()
                            .gap(px(chrome::GAP))
                            .child(
                                status_segment("status-terminals")
                                    .flex_shrink_0()
                                    .tooltip(text_tooltip("Focus terminal"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.focus_active(window, cx)
                                    }))
                                    .child(
                                        svg()
                                            .path("icons/terminal.svg")
                                            .size(px(12.0))
                                            .text_color(theme::ash())
                                            .group_hover("status-terminals", |style| {
                                                style.text_color(theme::bone())
                                            }),
                                    )
                                    .child(hover_label(
                                        "status-terminals",
                                        format!(
                                            "{terminal_count} terminal{}",
                                            if terminal_count == 1 { "" } else { "s" }
                                        ),
                                    )),
                            )
                            .when_some(main_changes, |footer, badge| footer.child(badge))
                            .when_some(save_status, |footer, status| {
                                footer.child(div().flex_shrink_0().child(status))
                            })
                            .child(div().flex_1())
                            .child(update_footer),
                    ),
            )
            .when_some(self.settings.clone(), |root, settings| {
                root.child(deferred(settings).with_priority(2))
            })
    }
}
