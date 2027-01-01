//! Settings for appearance, agents, workspace defaults, and shortcuts.
//!
//! Choices apply immediately. The dialog emits events; `TerminalManager` owns
//! background persistence and rebinding so a failed save never blocks typing.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::LazyLock;

use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, IntoElement, KeyBinding, KeyDownEvent, Keystroke, MouseButton, PathPromptOptions,
    Pixels, Render, Rgba, ScrollHandle, SharedString, Stateful, Subscription, Task, Window,
    actions, anchored, div, point, prelude::*, px,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    scroll::{Scrollbar, ScrollbarShow},
};

use super::controls::{
    ButtonVariant, FocusVisible, OnClickIf, action_button, button, check_mark, detail_text,
    focus_bar, icon_button, icon_svg, lazy_tooltip, text_tooltip,
};
use crate::fonts;
use crate::services::agent_instructions::{self, AgentInstructions};
use crate::services::capabilities::Provider;
use crate::services::keymap::{self, Keymap, Shortcut};
use crate::services::paths;
use crate::services::project_root::{self, ProjectRoot};
use crate::services::terminal_font::{AgentFont, TerminalFont};
use crate::services::terminal_shell::{self, ShellChoice, TerminalShell};
use crate::theme::{self, terminal_manager as chrome};

actions!(settings, [FocusNextControl, FocusPrevControl]);

const DIALOG_CONTEXT: &str = "SettingsDialog";
const CHIP_COLUMN_WIDTH: f32 = 204.0;
const ROW_BUTTON_WIDTH: f32 = 60.0;
fn theme_columns(width: f32) -> usize {
    if width < 580.0 { 3 } else { 4 }
}

static DEFAULT_CHIPS: LazyLock<Vec<Vec<SharedString>>> = LazyLock::new(|| {
    let defaults = Keymap::default();
    Shortcut::ALL
        .into_iter()
        .map(|s| {
            defaults
                .bindings(s)
                .iter()
                .map(|b| keymap::display(b).into())
                .collect()
        })
        .collect()
});

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SettingsEvent {
    AppearanceChanged(theme::Appearance),
    FontChanged(TerminalFont),
    AgentFontChanged(TerminalFont),
    InstructionsChanged(AgentInstructions),
    OpenInstructionFile(PathBuf),
    ShellChanged(TerminalShell),
    ProjectRootChanged(ProjectRoot),
    ShortcutChanged(Shortcut, Keystroke),
    ShortcutReset(Shortcut),
    AllShortcutsReset,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    Appearance,
    Agentic,
    Workspace,
    Keyboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontTarget {
    Terminal,
    Agentic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstructionScope {
    Global,
    Project,
}

struct ListState {
    cursor: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl ListState {
    fn new(cursor: usize, tab_stop: bool, cx: &mut Context<SettingsPanel>) -> Self {
        let scroll = ScrollHandle::new();
        if cursor > 0 {
            scroll.scroll_to_item(cursor);
        }
        Self {
            cursor,
            focus: cx.focus_handle().tab_stop(tab_stop),
            scroll,
        }
    }

    fn nav(&mut self, key: &str, len: usize) -> bool {
        if len == 0 {
            self.cursor = 0;
            return false;
        }
        let last = len.saturating_sub(1);
        match key {
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "down" => self.cursor = (self.cursor + 1).min(last),
            "home" => self.cursor = 0,
            "end" => self.cursor = last,
            _ => return false,
        }
        true
    }

    fn scroll_to_cursor(&self) {
        self.scroll.scroll_to_item(self.cursor);
    }
}

pub(crate) struct SettingsPanel {
    pub(super) project: Option<PathBuf>,
    config_dir: PathBuf,
    capabilities: super::capabilities::Overlay,
    tab: SettingsTab,
    content_scroll: ScrollHandle,
    // Merged typography pickers (Terminal & Editor + Agentic Chat)
    terminal_families: Cow<'static, [SharedString]>,
    agent_families: Cow<'static, [SharedString]>,
    font_menu_open: Option<FontTarget>,
    font_menu_dismissed: bool,
    font_menu: ListState,
    terminal_font_bounds: Option<Bounds<Pixels>>,
    agent_font_bounds: Option<Bounds<Pixels>>,
    terminal_font_trigger_focus: FocusHandle,
    agent_font_trigger_focus: FocusHandle,
    // Global + per-project Zeod AGENTS.md editor
    instructions_scope: InstructionScope,
    instructions_input: Entity<InputState>,
    suppress_instructions_sync: bool,
    instructions_notice: Option<SharedString>,
    // Shell picker
    shells: Vec<ShellChoice>,
    shell_menu_open: bool,
    shell_menu_dismissed: bool,
    shell: ListState,
    shell_bounds: Option<Bounds<Pixels>>,
    shell_trigger_focus: FocusHandle,
    // Theme & keyboard shortcuts
    appearance: ListState,
    shortcut: ListState,
    shortcut_filter: Entity<InputState>,
    shortcut_query: String,
    recording: Option<Shortcut>,
    rejection: Option<String>,
    // Focus & project root picker
    focus: FocusHandle,
    first_stop: FocusHandle,
    last_stop: FocusHandle,
    project_root_choose_focus: FocusHandle,
    project_root_picker_pending: bool,
    project_root_error: Option<String>,
    project_root_exists: Option<bool>,
    _project_root_check: Option<Task<()>>,
    _recorder: Option<Subscription>,
    _shell_discovery: Task<()>,
    _input_subs: [Subscription; 2],
    _observers: [Subscription; 6],
}

impl EventEmitter<SettingsEvent> for SettingsPanel {}

impl SettingsPanel {
    fn font_for(target: FontTarget, cx: &App) -> &TerminalFont {
        match target {
            FontTarget::Terminal => TerminalFont::global(cx),
            FontTarget::Agentic => AgentFont::global(cx),
        }
    }

    fn font_event(target: FontTarget, font: TerminalFont) -> SettingsEvent {
        match target {
            FontTarget::Terminal => SettingsEvent::FontChanged(font),
            FontTarget::Agentic => SettingsEvent::AgentFontChanged(font),
        }
    }

    fn families_for(target: FontTarget, cx: &App) -> Cow<'static, [SharedString]> {
        let base = match target {
            FontTarget::Terminal => fonts::terminal_families(cx),
            FontTarget::Agentic => fonts::agent_families(cx),
        };
        let current = &Self::font_for(target, cx).family;
        if base.iter().any(|f| f == current) {
            Cow::Borrowed(base)
        } else {
            let mut list = base.to_vec();
            list.push(current.clone());
            Cow::Owned(list)
        }
    }

    fn current_families(&self, target: FontTarget) -> &[SharedString] {
        match target {
            FontTarget::Terminal => &self.terminal_families,
            FontTarget::Agentic => &self.agent_families,
        }
    }

    pub(crate) fn new(
        tab: SettingsTab,
        project: Option<PathBuf>,
        config_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let terminal_families = Self::families_for(FontTarget::Terminal, cx);
        let agent_families = Self::families_for(FontTarget::Agentic, cx);

        let mut shells = vec![ShellChoice::system_default()];
        let active_shell = TerminalShell::global(cx);
        if let Some(program) = &active_shell.program {
            shells.push(ShellChoice::from_path(program));
        }
        let shell_cursor = shells
            .iter()
            .position(|c| c.shell.same(active_shell))
            .unwrap_or(0);
        let discovery = cx
            .background_executor()
            .spawn(async { terminal_shell::discover_shells() });
        let shell_discovery = cx.spawn(async move |panel, cx| {
            let mut discovered = discovery.await;
            let _ = panel.update(cx, |panel, cx| {
                let active = TerminalShell::global(cx);
                if let Some(p) = &active.program
                    && !discovered.iter().any(|c| c.shell.same(active))
                {
                    discovered.push(ShellChoice::from_path(p));
                }
                panel.shells = discovered;
                panel.shell.cursor = panel.shell_index(active).unwrap_or(0);
                cx.notify();
            });
        });

        let appearance_cursor = theme::Appearance::ALL
            .iter()
            .position(|a| *a == theme::appearance())
            .unwrap_or(0);

        let initial_instructions_text = AgentInstructions::global(cx).global_text.clone();
        let instructions_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .multi_line(true)
                .rows(8)
                .placeholder(
                    "Personal cross-project rules for all Codex and Antigravity panes (e.g. response style, verification habits, agent-bridge guidance)…",
                );
            if !initial_instructions_text.is_empty() {
                input.set_value(initial_instructions_text, window, cx);
            }
            input
        });
        let instructions_sub = cx.subscribe(&instructions_input, |panel, input, ev, cx| {
            if matches!(ev, InputEvent::Change) && !panel.suppress_instructions_sync {
                let text = input.read(cx).value().to_string();
                panel.on_instructions_edited(text, cx);
            }
        });

        let shortcut_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter shortcuts…"));
        let filter_sub = cx.subscribe(&shortcut_filter, |panel, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                panel.shortcut_query = input.read(cx).value().trim().to_ascii_lowercase();
                panel.shortcut.cursor = 0;
                panel.shortcut.scroll.scroll_to_item(0);
                cx.notify();
            }
        });

        let mut panel = Self {
            project,
            config_dir,
            capabilities: None,
            tab,
            content_scroll: ScrollHandle::new(),
            terminal_families,
            agent_families,
            font_menu_open: None,
            font_menu_dismissed: false,
            font_menu: ListState::new(0, false, cx),
            terminal_font_bounds: None,
            agent_font_bounds: None,
            terminal_font_trigger_focus: cx.focus_handle().tab_stop(true),
            agent_font_trigger_focus: cx.focus_handle().tab_stop(true),
            instructions_scope: InstructionScope::Global,
            instructions_input,
            suppress_instructions_sync: false,
            instructions_notice: None,
            shells,
            shell_menu_open: false,
            shell_menu_dismissed: false,
            shell: ListState::new(shell_cursor, false, cx),
            shell_bounds: None,
            shell_trigger_focus: cx.focus_handle().tab_stop(true),
            appearance: ListState::new(appearance_cursor, true, cx),
            shortcut: ListState::new(0, true, cx),
            shortcut_filter,
            shortcut_query: String::new(),
            recording: None,
            rejection: None,
            focus: cx.focus_handle(),
            first_stop: cx.focus_handle().tab_stop(true),
            last_stop: cx.focus_handle().tab_stop(true),
            project_root_choose_focus: cx.focus_handle().tab_stop(true),
            project_root_picker_pending: false,
            project_root_error: None,
            project_root_exists: None,
            _project_root_check: None,
            _recorder: None,
            _shell_discovery: shell_discovery,
            _input_subs: [instructions_sub, filter_sub],
            _observers: [
                cx.observe_global::<Keymap>(|_, cx| cx.notify()),
                cx.observe_global::<AgentFont>(|panel, cx| {
                    panel.agent_families = Self::families_for(FontTarget::Agentic, cx);
                    cx.notify();
                }),
                cx.observe_global::<TerminalFont>(|panel, cx| {
                    panel.terminal_families = Self::families_for(FontTarget::Terminal, cx);
                    cx.notify();
                }),
                cx.observe_global::<AgentInstructions>(|_, cx| cx.notify()),
                cx.observe_global::<TerminalShell>(|_, cx| cx.notify()),
                cx.observe_global::<ProjectRoot>(|panel, cx| {
                    panel.refresh_project_root_status(cx);
                    cx.notify();
                }),
            ],
        };
        panel.refresh_project_root_status(cx);
        panel
    }

    /// Deeper context outranks Root's Tab bindings so focus stays inside the dialog.
    pub(crate) fn bind_keys(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("tab", FocusNextControl, Some(DIALOG_CONTEXT)),
            KeyBinding::new("shift-tab", FocusPrevControl, Some(DIALOG_CONTEXT)),
        ]);
    }

    pub(crate) fn initial_focus(&self) -> &FocusHandle {
        if self.tab == SettingsTab::Workspace {
            &self.project_root_choose_focus
        } else {
            &self.focus
        }
    }

    pub(crate) fn picker_pending(&self) -> bool {
        self.project_root_picker_pending
    }

    pub(crate) fn sync_instructions_from_global(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let desired = self.active_instructions_text(cx).to_owned();
        if self.instructions_input.read(cx).value().as_str() == desired {
            return;
        }
        self.suppress_instructions_sync = true;
        self.instructions_input
            .update(cx, |input, cx| input.set_value(desired, window, cx));
        self.suppress_instructions_sync = false;
        cx.notify();
    }

    fn active_instructions_text<'a>(&self, cx: &'a App) -> &'a str {
        let instructions = AgentInstructions::global(cx);
        match self.instructions_scope {
            InstructionScope::Global => instructions.global_text.as_str(),
            InstructionScope::Project => self
                .project
                .as_deref()
                .map_or("", |dir| instructions.project_text(dir)),
        }
    }

    fn active_instructions_enabled(&self, cx: &App) -> bool {
        let instructions = AgentInstructions::global(cx);
        match self.instructions_scope {
            InstructionScope::Global => instructions.global_enabled,
            InstructionScope::Project => self
                .project
                .as_deref()
                .is_some_and(|dir| instructions.project_enabled(dir)),
        }
    }

    fn active_instructions_path(&self) -> Option<PathBuf> {
        match self.instructions_scope {
            InstructionScope::Global => {
                Some(agent_instructions::global_file_path(&self.config_dir))
            }
            InstructionScope::Project => self
                .project
                .as_deref()
                .map(|dir| agent_instructions::project_file_path(&self.config_dir, dir)),
        }
    }

    fn active_project_name(&self) -> Option<String> {
        self.project.as_deref().map(|dir| {
            dir.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| dir.to_string_lossy().into_owned())
        })
    }

    fn select_instruction_scope(
        &mut self,
        scope: InstructionScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.instructions_scope == scope {
            return;
        }
        if scope == InstructionScope::Project && self.project.is_none() {
            return;
        }
        self.instructions_scope = scope;
        self.instructions_notice = None;
        let next_text = self.active_instructions_text(cx).to_owned();
        let placeholder = match scope {
            InstructionScope::Global => {
                "Personal cross-project rules for all Codex and Antigravity panes (e.g. response style, verification habits, agent-bridge guidance)…".to_owned()
            }
            InstructionScope::Project => {
                let name = self
                    .active_project_name()
                    .unwrap_or_else(|| "this project".to_owned());
                format!(
                    "Project-specific Zeod rules for {name} (saved in Zeod's config directory — never dirties this repo's Git status)…"
                )
            }
        };
        self.suppress_instructions_sync = true;
        self.instructions_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value(next_text, window, cx);
        });
        self.suppress_instructions_sync = false;
        cx.notify();
    }

    fn on_instructions_edited(&mut self, text: String, cx: &mut Context<Self>) {
        let mut next = AgentInstructions::global(cx).clone();
        match self.instructions_scope {
            InstructionScope::Global => {
                if next.global_text == text {
                    return;
                }
                next.set_global_text(text);
            }
            InstructionScope::Project => {
                let Some(project) = self.project.as_deref() else {
                    return;
                };
                if next.project_text(project) == text {
                    return;
                }
                next.set_project_text(project, text);
            }
        }
        self.instructions_notice = None;
        cx.emit(SettingsEvent::InstructionsChanged(next));
        cx.notify();
    }

    fn toggle_active_instructions_enabled(&mut self, cx: &mut Context<Self>) {
        let mut next = AgentInstructions::global(cx).clone();
        match self.instructions_scope {
            InstructionScope::Global => next.set_global_enabled(!next.global_enabled),
            InstructionScope::Project => {
                let Some(project) = self.project.as_deref() else {
                    return;
                };
                let enabled = next.project_enabled(project);
                next.set_project_enabled(project, !enabled);
            }
        }
        cx.emit(SettingsEvent::InstructionsChanged(next));
        cx.notify();
    }

    fn clear_active_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = AgentInstructions::global(cx).clone();
        match self.instructions_scope {
            InstructionScope::Global => next.set_global_text(String::new()),
            InstructionScope::Project => {
                let Some(project) = self.project.as_deref() else {
                    return;
                };
                next.set_project_text(project, String::new());
            }
        }
        self.suppress_instructions_sync = true;
        self.instructions_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.suppress_instructions_sync = false;
        cx.emit(SettingsEvent::InstructionsChanged(next));
        cx.notify();
    }

    fn reset_all_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = AgentInstructions::global(cx).clone();
        match self.instructions_scope {
            InstructionScope::Global => {
                next.set_global_enabled(true);
                next.set_global_text(String::new());
            }
            InstructionScope::Project => {
                if let Some(project) = self.project.as_deref() {
                    next.set_project_enabled(project, true);
                    next.set_project_text(project, String::new());
                }
            }
        }
        self.suppress_instructions_sync = true;
        self.instructions_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.suppress_instructions_sync = false;
        cx.emit(SettingsEvent::InstructionsChanged(next));
        cx.notify();
    }

    fn open_active_instructions_in_editor(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.active_instructions_path() else {
            return;
        };
        if self.project.is_none() {
            self.instructions_notice =
                Some("Open a project first to open files in a Zeod editor tab.".into());
            cx.notify();
            return;
        }
        cx.emit(SettingsEvent::OpenInstructionFile(path));
    }

    fn reveal_active_instructions(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.active_instructions_path() else {
            return;
        };
        let content = self.active_instructions_text(cx).to_owned();
        let bg = cx.background_executor().clone();
        let target = path.clone();
        let work =
            bg.spawn(async move { agent_instructions::ensure_file_exists(&target, &content) });
        cx.spawn(async move |panel, cx| {
            let res = work.await;
            let _ = panel.update(cx, |p, cx| {
                match res {
                    Ok(()) => {
                        p.instructions_notice = None;
                        cx.reveal_path(&path);
                    }
                    Err(_) => {
                        p.instructions_notice =
                            Some("Could not create the AGENTS.md file on disk.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_project_root_status(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = ProjectRoot::global(cx).directory.clone() else {
            self.project_root_exists = None;
            self._project_root_check = None;
            return;
        };
        self.project_root_exists = None;
        let check = cx.background_executor().spawn(async move { dir.is_dir() });
        self._project_root_check = Some(cx.spawn(async move |panel, cx| {
            let exists = check.await;
            let _ = panel.update(cx, |p, cx| {
                p.project_root_exists = Some(exists);
                cx.notify();
            });
        }));
    }

    fn choose_project_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_root_picker_pending {
            return;
        }
        self.project_root_picker_pending = true;
        self.project_root_error = None;
        let bg = cx.background_executor().clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose default projects folder".into()),
        });
        cx.spawn_in(window, async move |panel, cx| {
            let result = match picker.await {
                Ok(Ok(Some(paths))) => {
                    bg.spawn(async move {
                        let Some(path) = paths.into_iter().next() else {
                            return Ok(None);
                        };
                        let path = std::fs::canonicalize(path).map_err(|_| ())?;
                        path.is_dir()
                            .then(|| paths::without_windows_verbatim_prefix(&path))
                            .ok_or(())
                            .map(Some)
                    })
                    .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(()),
            };
            let _ = cx.update(|w, cx| {
                let _ = panel.update(cx, |p, cx| {
                    p.project_root_picker_pending = false;
                    match result {
                        Ok(Some(path)) => {
                            p.project_root_error = None;
                            let next = ProjectRoot::with_directory(path);
                            if !ProjectRoot::global(cx).same(&next) {
                                cx.emit(SettingsEvent::ProjectRootChanged(next));
                            } else {
                                p.refresh_project_root_status(cx);
                            }
                        }
                        Ok(None) => {}
                        Err(()) => {
                            p.project_root_error = Some(
                                "The selected folder could not be opened. Choose an accessible folder."
                                    .into(),
                            );
                        }
                    }
                    w.focus(&p.project_root_choose_focus);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn clear_project_root(&mut self, cx: &mut Context<Self>) {
        if self.project_root_picker_pending {
            return;
        }
        self.project_root_error = None;
        let default = ProjectRoot::default();
        if !ProjectRoot::global(cx).same(&default) {
            cx.emit(SettingsEvent::ProjectRootChanged(default));
        }
        cx.notify();
    }

    fn shell_index(&self, shell: &TerminalShell) -> Option<usize> {
        self.shells.iter().position(|c| c.shell.same(shell))
    }

    fn active_shell(&self, active: &TerminalShell) -> ShellChoice {
        self.shell_index(active)
            .map(|i| self.shells[i].clone())
            .unwrap_or_else(|| {
                active
                    .program
                    .as_deref()
                    .map_or_else(ShellChoice::system_default, ShellChoice::from_path)
            })
    }

    fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if self.tab == tab || self.project_root_picker_pending {
            return;
        }
        self.stop_recording();
        self.shell_menu_open = false;
        self.font_menu_open = None;
        self.tab = tab;
        self.content_scroll.scroll_to_item(0);
        match tab {
            SettingsTab::Appearance => {
                self.terminal_families = Self::families_for(FontTarget::Terminal, cx);
                self.agent_families = Self::families_for(FontTarget::Agentic, cx);
            }
            SettingsTab::Workspace => self.refresh_project_root_status(cx),
            SettingsTab::Agentic => {}
            SettingsTab::Keyboard => self.shortcut.scroll.scroll_to_item(0),
        }
        cx.notify();
    }

    fn set_font_menu_open(
        &mut self,
        target: Option<FontTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev = self.font_menu_open;
        self.shell_menu_open = false;
        self.font_menu_open = target;
        if let Some(which) = target {
            let current = &Self::font_for(which, cx).family;
            let idx = self
                .current_families(which)
                .iter()
                .position(|f| f == current)
                .unwrap_or(0);
            self.font_menu.cursor = idx;
            self.font_menu.scroll_to_cursor();
            window.focus(&self.font_menu.focus);
        } else if self.font_menu.focus.is_focused(window) {
            match prev {
                Some(FontTarget::Agentic) => window.focus(&self.agent_font_trigger_focus),
                _ => window.focus(&self.terminal_font_trigger_focus),
            }
        }
        cx.notify();
    }

    fn choose_font_family(
        &mut self,
        target: FontTarget,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(family) = self.current_families(target).get(index).cloned() else {
            return;
        };
        self.font_menu.cursor = index;
        self.font_menu_open = None;
        window.focus(match target {
            FontTarget::Terminal => &self.terminal_font_trigger_focus,
            FontTarget::Agentic => &self.agent_font_trigger_focus,
        });
        let font = Self::font_for(target, cx);
        if font.family != family {
            cx.emit(Self::font_event(target, font.with_family(family)));
        }
        cx.notify();
    }

    fn step_font(
        &mut self,
        target: FontTarget,
        step: fn(&TerminalFont, i8) -> Option<TerminalFont>,
        dir: i8,
        cx: &mut Context<Self>,
    ) {
        if let Some(font) = step(Self::font_for(target, cx), dir) {
            cx.emit(Self::font_event(target, font));
        }
    }

    fn sync_agentic_to_terminal(&mut self, cx: &mut Context<Self>) {
        let terminal = TerminalFont::global(cx).clone();
        if *AgentFont::global(cx) != terminal {
            cx.emit(SettingsEvent::AgentFontChanged(terminal));
            cx.notify();
        }
    }

    fn reset_fonts(&mut self, cx: &mut Context<Self>) {
        self.font_menu_open = None;
        let default_terminal = TerminalFont::default();
        if *TerminalFont::global(cx) != default_terminal {
            cx.emit(SettingsEvent::FontChanged(default_terminal));
        }
        let default_agent = AgentFont::defaults().clone();
        if *AgentFont::global(cx) != default_agent {
            cx.emit(SettingsEvent::AgentFontChanged(default_agent));
        }
        cx.notify();
    }

    fn reset_appearance_tab(&mut self, cx: &mut Context<Self>) {
        self.reset_theme(cx);
        self.reset_fonts(cx);
    }

    fn reset_workspace_tab(&mut self, cx: &mut Context<Self>) {
        self.shell_menu_open = false;
        let default_shell = TerminalShell::default();
        if !TerminalShell::global(cx).same(&default_shell) {
            self.shell.cursor = 0;
            cx.emit(SettingsEvent::ShellChanged(default_shell));
        }
        self.clear_project_root(cx);
        cx.notify();
    }

    fn set_shell_menu_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.font_menu_open = None;
        self.shell_menu_open = open;
        if open {
            self.shell.cursor = self.shell_index(TerminalShell::global(cx)).unwrap_or(0);
            self.shell.scroll_to_cursor();
            window.focus(&self.shell.focus);
        } else if self.shell.focus.is_focused(window) {
            window.focus(&self.shell_trigger_focus);
        }
        cx.notify();
    }

    fn choose_shell(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.shells.get(index).cloned() else {
            return;
        };
        self.shell.cursor = index;
        self.shell_menu_open = false;
        window.focus(&self.shell_trigger_focus);
        if !TerminalShell::global(cx).same(&choice.shell) {
            cx.emit(SettingsEvent::ShellChanged(choice.shell));
        }
        cx.notify();
    }

    fn choose_appearance(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(&appearance) = theme::Appearance::ALL.get(index) else {
            return;
        };
        self.appearance.cursor = index;
        if theme::appearance() != appearance {
            cx.emit(SettingsEvent::AppearanceChanged(appearance));
        }
        cx.notify();
    }

    fn reset_theme(&mut self, cx: &mut Context<Self>) {
        let default = theme::Appearance::default();
        self.appearance.cursor = theme::Appearance::ALL
            .iter()
            .position(|a| *a == default)
            .unwrap_or(0);
        if theme::appearance() != default {
            cx.emit(SettingsEvent::AppearanceChanged(default));
        }
        cx.notify();
    }

    /// Capture the next chord before GPUI resolves it so pressing an existing shortcut records it.
    fn start_recording(&mut self, shortcut: Shortcut, cx: &mut Context<Self>) {
        self.recording = Some(shortcut);
        self.rejection = None;
        let panel = cx.weak_entity();
        self._recorder = Some(cx.intercept_keystrokes(move |event, _, cx| {
            cx.stop_propagation();
            let ks = event.keystroke.clone();
            let _ = panel.update(cx, |p, cx| p.record(ks, cx));
        }));
        cx.notify();
    }

    fn stop_recording(&mut self) {
        self.recording = None;
        self.rejection = None;
        self._recorder = None;
    }

    fn record(&mut self, keystroke: Keystroke, cx: &mut Context<Self>) {
        let Some(shortcut) = self.recording else {
            return;
        };
        if keymap::is_modifier_key(&keystroke.key) {
            return;
        }
        if keystroke.key == "escape" && !keystroke.modifiers.modified() {
            self.stop_recording();
            cx.notify();
            return;
        }
        match Keymap::global(cx).check(shortcut, &keystroke) {
            Ok(()) => {
                self.stop_recording();
                cx.emit(SettingsEvent::ShortcutChanged(shortcut, keystroke));
            }
            Err(rejection) => self.rejection = Some(rejection.message()),
        }
        cx.notify();
    }

    fn filtered_shortcuts(&self) -> Vec<(usize, Shortcut)> {
        Shortcut::ALL
            .into_iter()
            .enumerate()
            .filter(|(_, s)| {
                self.shortcut_query.is_empty()
                    || s.label()
                        .to_ascii_lowercase()
                        .contains(&self.shortcut_query)
                    || s.group()
                        .label()
                        .to_ascii_lowercase()
                        .contains(&self.shortcut_query)
            })
            .collect()
    }

    fn toggle_recording_shortcut(
        &mut self,
        shortcut: Shortcut,
        visible_idx: usize,
        cx: &mut Context<Self>,
    ) {
        self.shortcut.cursor = visible_idx;
        if self.recording == Some(shortcut) {
            self.stop_recording();
            cx.notify();
        } else {
            self.start_recording(shortcut, cx);
        }
    }

    fn reset_shortcut_item(
        &mut self,
        shortcut: Shortcut,
        visible_idx: usize,
        cx: &mut Context<Self>,
    ) {
        self.shortcut.cursor = visible_idx;
        self.stop_recording();
        if Keymap::global(cx).is_customized(shortcut) {
            cx.emit(SettingsEvent::ShortcutReset(shortcut));
        }
        cx.notify();
    }

    fn on_theme_grid_key(&mut self, event: &KeyDownEvent, columns: usize, cx: &mut Context<Self>) {
        let len = theme::Appearance::ALL.len();
        let last = len.saturating_sub(1);
        match event.keystroke.key.as_str() {
            "left" => self.appearance.cursor = self.appearance.cursor.saturating_sub(1),
            "right" => self.appearance.cursor = (self.appearance.cursor + 1).min(last),
            "up" => self.appearance.cursor = self.appearance.cursor.saturating_sub(columns),
            "down" => self.appearance.cursor = (self.appearance.cursor + columns).min(last),
            "home" => self.appearance.cursor = 0,
            "end" => self.appearance.cursor = last,
            "enter" | "space" => self.choose_appearance(self.appearance.cursor, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_font_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.font_menu_open else {
            return;
        };
        let len = self.current_families(target).len();
        let key = event.keystroke.key.as_str();
        if self.font_menu.nav(key, len) {
            self.font_menu.scroll_to_cursor();
        } else {
            match key {
                "enter" | "space" => {
                    self.choose_font_family(target, self.font_menu.cursor, window, cx)
                }
                "escape" => self.set_font_menu_open(None, window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_shell_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if self.shell.nav(key, self.shells.len()) {
            self.shell.scroll_to_cursor();
        } else {
            match key {
                "enter" | "space" => self.choose_shell(self.shell.cursor, window, cx),
                "escape" => self.set_shell_menu_open(false, window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_shortcut_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let visible = self.filtered_shortcuts();
        if visible.is_empty() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if self.shortcut.nav(key, visible.len()) {
            self.shortcut
                .scroll
                .scroll_to_item(filtered_child_index(&visible, self.shortcut.cursor));
        } else if let Some(&(_, shortcut)) = visible.get(self.shortcut.cursor) {
            match key {
                "enter" => self.toggle_recording_shortcut(shortcut, self.shortcut.cursor, cx),
                "delete" | "backspace" => {
                    self.reset_shortcut_item(shortcut, self.shortcut.cursor, cx)
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Keep focus movement inside the dialog: Tab and Shift+F6 wrap at either end.
    fn step_dialog_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell_menu_open {
            self.shell_menu_open = false;
            window.focus(&self.shell_trigger_focus);
            cx.notify();
        }
        if self.font_menu_open.is_some() {
            self.set_font_menu_open(None, window, cx);
        }
        if forward {
            window.focus_next();
        } else {
            window.focus_prev();
        }
        if !self.focus.contains_focused(window, cx) {
            window.focus(if forward {
                &self.first_stop
            } else {
                &self.last_stop
            });
        }
    }

    fn on_dialog_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" if self.font_menu_open.is_some() => self.set_font_menu_open(None, window, cx),
            "escape" if self.shell_menu_open => self.set_shell_menu_open(false, window, cx),
            "escape"
                if self.tab == SettingsTab::Keyboard
                    && !self.shortcut_query.is_empty()
                    && self
                        .shortcut_filter
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window) =>
            {
                self.shortcut_filter
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            "escape" if !self.project_root_picker_pending => cx.emit(SettingsEvent::Closed),
            "f6" if event.keystroke.modifiers.shift => self.step_dialog_focus(false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn show_capabilities(&mut self, provider: Provider, w: &mut Window, cx: &mut Context<Self>) {
        use crate::services::capabilities::{Page, Source};
        let Some(cwd) = self.project.clone() else {
            return;
        };
        let source = Source {
            provider,
            cwd,
            servers: vec![],
            client: None,
            commands: vec![],
            in_pane: false,
        };
        let sheet = cx.new(|cx| super::capabilities::Sheet::new(source, Page::Mcp, w, cx));
        let sub = cx.subscribe_in(&sheet, w, |v, _, _, w, cx| {
            v.capabilities = None;
            v.initial_focus().focus(w);
            cx.notify();
        });
        sheet.update(cx, |v, cx| v.focus(w, cx));
        self.capabilities = Some((sheet, sub));
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_close = !self.project_root_picker_pending;
        let tabs = [
            (
                "settings-tab-appearance",
                "Appearance",
                SettingsTab::Appearance,
            ),
            ("settings-tab-agentic", "Agentic", SettingsTab::Agentic),
            (
                "settings-tab-workspace",
                "Workspace",
                SettingsTab::Workspace,
            ),
            ("settings-tab-keyboard", "Keyboard", SettingsTab::Keyboard),
        ];
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .bg(theme::chrome())
            .border_b_1()
            .border_color(theme::edge())
            .child(
                div()
                    .h(px(52.0))
                    .pl(px(22.0))
                    .pr(px(14.0))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .font_family(chrome::HEADING_FONT)
                            .text_size(px(chrome::DIALOG_HEADING_SIZE))
                            .line_height(px(30.0))
                            .child("Settings"),
                    )
                    .child(div().flex_1().min_w_0().when_some(
                        self.active_project_name(),
                        |el, name| {
                            el.child(
                                div()
                                    .id("settings-active-project")
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when_some(self.project.as_ref(), |el, path| {
                                        el.tooltip(text_tooltip(
                                            path.to_string_lossy().into_owned(),
                                        ))
                                    })
                                    .child(icon_svg("icons/folder.svg", 13.0, theme::ash()))
                                    .child(detail_text(name).min_w_0().truncate()),
                            )
                        },
                    ))
                    .child(
                        icon_button(
                            "settings-close",
                            "icons/close.svg",
                            chrome::ICON_SIZE,
                            chrome::CONTROL_HEIGHT,
                            can_close,
                        )
                        .when(can_close, |el| el.track_focus(&self.first_stop))
                        .tooltip(text_tooltip("Close settings · Esc"))
                        .on_click_if(
                            can_close,
                            cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .px(px(14.0))
                    .gap(px(8.0))
                    .children(
                        tabs.into_iter()
                            .enumerate()
                            .map(|(index, (id, label, tab))| {
                                let selected = self.tab == tab;
                                div()
                                    .id(id)
                                    .when(index == 0 && !can_close, |el| {
                                        el.track_focus(&self.first_stop)
                                    })
                                    .tab_index(0)
                                    .h(px(36.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .border_b_2()
                                    .border_color(if selected {
                                        theme::focus()
                                    } else {
                                        theme::chrome()
                                    })
                                    .text_color(if selected {
                                        theme::bone()
                                    } else {
                                        theme::ash()
                                    })
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                                    .focus_visible(|s| {
                                        s.bg(theme::selection()).border_color(theme::focus())
                                    })
                                    .on_click(cx.listener(move |v, _, _, cx| v.select_tab(tab, cx)))
                                    .child(label)
                            }),
                    ),
            )
    }

    fn compact_stepper(
        &self,
        id_prefix: &'static str,
        target: FontTarget,
        value: String,
        down_tip: &'static str,
        up_tip: &'static str,
        can_down: bool,
        can_up: bool,
        step: fn(&TerminalFont, i8) -> Option<TerminalFont>,
        cx: &Context<Self>,
    ) -> Div {
        let btn = |idx: usize, glyph: &'static str, tip: &'static str, ok: bool, dir: i8| {
            div()
                .id((id_prefix, idx))
                .size(px(chrome::STEPPER_BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_size(px(15.0))
                .text_color(if ok { theme::bone() } else { theme::smoke() })
                .tab_index(0)
                .tooltip(text_tooltip(tip))
                .when(!ok, |b| b.opacity(0.4))
                .when(ok, |b| {
                    b.cursor_pointer()
                        .hover(|s| s.bg(theme::panel_hover()))
                        .active(|s| s.bg(theme::selection()))
                })
                .focus_visible(|s| s.bg(theme::selection()))
                .on_click_if(
                    ok,
                    cx.listener(move |v, _, _, cx| v.step_font(target, step, dir, cx)),
                )
                .child(glyph)
        };
        div()
            .h(px(chrome::STEPPER_BUTTON))
            .flex_shrink_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .rounded(px(chrome::CONTROL_RADIUS))
            .border_1()
            .border_color(theme::edge())
            .bg(theme::floor())
            .child(btn(0, "−", down_tip, can_down, -1))
            .child(
                div()
                    .w(px(54.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_l_1()
                    .border_r_1()
                    .border_color(theme::edge())
                    .font_family(theme::mono())
                    .text_size(px(12.0))
                    .text_color(theme::bone())
                    .child(value),
            )
            .child(btn(1, "+", up_tip, can_up, 1))
    }

    fn font_row(&self, target: FontTarget, title: &'static str, cx: &mut Context<Self>) -> Div {
        let font = Self::font_for(target, cx).clone();
        let open = self.font_menu_open == Some(target);
        let (trigger_id, size_id, lh_id, trigger_focus) = match target {
            FontTarget::Terminal => (
                "settings-font-terminal-trigger",
                "term-size",
                "term-lh",
                &self.terminal_font_trigger_focus,
            ),
            FontTarget::Agentic => (
                "settings-font-agentic-trigger",
                "agent-size",
                "agent-lh",
                &self.agent_font_trigger_focus,
            ),
        };
        let shrink = font.stepped_size(-1).is_some();
        let grow = font.stepped_size(1).is_some();
        let tighten = font.stepped_line_height(-1).is_some();
        let loosen = font.stepped_line_height(1).is_some();

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .w(px(148.0))
                    .flex_shrink_0()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(164.0))
                    .on_children_prepainted(cx.processor(move |v, b: Vec<Bounds<Pixels>>, _, _| {
                        match target {
                            FontTarget::Terminal => v.terminal_font_bounds = b.first().copied(),
                            FontTarget::Agentic => v.agent_font_bounds = b.first().copied(),
                        }
                    }))
                    .child(
                        div()
                            .id(trigger_id)
                            .track_focus(trigger_focus)
                            .h(px(chrome::STEPPER_BUTTON))
                            .w_full()
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(if open { theme::focus() } else { theme::edge() })
                            .bg(if open {
                                theme::selection()
                            } else {
                                theme::floor()
                            })
                            .tab_index(0)
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if open {
                                    theme::selection()
                                } else {
                                    theme::panel_hover()
                                })
                            })
                            .focus_visible(|s| s.border_color(theme::focus()))
                            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                                if matches!(e.keystroke.key.as_str(), "down" | "enter" | "space") {
                                    cx.stop_propagation();
                                    v.set_font_menu_open(Some(target), w, cx);
                                }
                            }))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let next = if v.font_menu_open == Some(target) {
                                    None
                                } else {
                                    Some(target)
                                };
                                v.set_font_menu_open(next, w, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(font.family.clone())
                                    .text_size(px(13.0))
                                    .text_color(theme::bone())
                                    .child(font.family.clone()),
                            )
                            .child(icon_svg(
                                if open {
                                    "icons/chevron-up.svg"
                                } else {
                                    "icons/chevron-down.svg"
                                },
                                12.0,
                                theme::ash(),
                            )),
                    ),
            )
            .child(self.compact_stepper(
                size_id,
                target,
                format!("{} px", font.size),
                "Smaller text (9–24 px)",
                "Larger text (9–24 px)",
                shrink,
                grow,
                TerminalFont::stepped_size,
                cx,
            ))
            .child(self.compact_stepper(
                lh_id,
                target,
                format!("{:.1}×", font.line_height),
                "Tighter line height (1.0–1.8×)",
                "Looser line height (1.0–1.8×)",
                tighten,
                loosen,
                TerminalFont::stepped_line_height,
                cx,
            ))
    }

    fn font_menu(
        &self,
        target: FontTarget,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let families = self.current_families(target);
        let current = &Self::font_for(target, cx).family;
        let list_focused = self.font_menu.focus.is_focused(window);
        let bounds = match target {
            FontTarget::Terminal => self.terminal_font_bounds,
            FontTarget::Agentic => self.agent_font_bounds,
        };
        div()
            .id("settings-font-menu")
            .track_focus(&self.font_menu.focus)
            .track_scroll(&self.font_menu.scroll)
            .occlude()
            .w(px(width))
            .max_h(px(240.0))
            .overflow_y_scroll()
            .p(px(chrome::MENU_INSET))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .rounded(px(6.0))
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge_hard())
            .font_family(chrome::CHROME_FONT)
            .text_size(px(chrome::CONTROL_TEXT_SIZE))
            .line_height(px(chrome::CONTROL_LINE_HEIGHT))
            .text_color(theme::bone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |v, e: &gpui::MouseDownEvent, w, cx| {
                if v.font_menu_open.is_some() && !bounds.is_some_and(|b| b.contains(&e.position)) {
                    v.font_menu_dismissed = true;
                    let weak = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |v, _| v.font_menu_dismissed = false);
                    });
                    v.set_font_menu_open(None, w, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| v.on_font_menu_key(e, w, cx)))
            .children(families.iter().enumerate().map(|(index, name)| {
                selector_row(
                    ("settings-font-option", index),
                    self.font_menu.cursor == index,
                    list_focused,
                    name == current,
                    cx.listener(move |v, _, w, cx| v.choose_font_family(target, index, w, cx)),
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(name.clone())
                        .text_size(px(13.5))
                        .child(name.clone()),
                )
                .h(px(chrome::OPTION_ROW_HEIGHT))
                .px(px(chrome::COMPACT_GAP))
                .rounded(px(chrome::CONTROL_RADIUS))
            }))
    }

    fn appearance_tab(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let columns = theme_columns(width);
        let active = theme::appearance();
        let grid_focused = self.appearance.focus.is_focused(window);
        let term_font = TerminalFont::global(cx).clone();
        let agent_font = AgentFont::global(cx).clone();
        let prompt = TerminalShell::global(cx).prompt_preview();
        let fonts_differ = term_font != agent_font;
        let fonts_modified = !term_font.is_default() || agent_font != *AgentFont::defaults();

        self.scrollable_page(
            "settings-appearance",
            vec![
                settings_section()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .h(px(24.0))
                            .child(section_title("Color theme"))
                            .when(active != theme::Appearance::default(), |row| {
                                row.child(
                                    button(
                                        "settings-reset-theme-inline",
                                        "Reset theme",
                                        ButtonVariant::Quiet,
                                        24.0,
                                        8.0,
                                        true,
                                    )
                                    .on_click(cx.listener(|v, _, _, cx| v.reset_theme(cx))),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("settings-themes")
                            .track_focus(&self.appearance.focus)
                            .tab_index(0)
                            .grid()
                            .grid_cols(columns as u16)
                            .gap(px(6.0))
                            .p(px(2.0))
                            .rounded(px(6.0))
                            .focus_visible(|s| s.border_1().border_color(theme::focus()))
                            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, _, cx| {
                                v.on_theme_grid_key(e, columns, cx)
                            }))
                            .children(theme::Appearance::ALL.into_iter().enumerate().map(
                                |(index, appearance)| {
                                    let is_active = appearance == active;
                                    let is_cursor = self.appearance.cursor == index && grid_focused;
                                    div()
                                        .id(("settings-theme", index))
                                        .debug_selector(move || format!("settings-theme-{index}"))
                                        .h(px(36.0))
                                        .px(px(7.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(7.0))
                                        .rounded(px(chrome::CONTROL_RADIUS))
                                        .border_1()
                                        .border_color(if is_cursor {
                                            theme::focus()
                                        } else if is_active {
                                            theme::selection()
                                        } else {
                                            theme::canvas()
                                        })
                                        .bg(if is_active {
                                            theme::selection()
                                        } else {
                                            theme::canvas()
                                        })
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme::panel_hover()))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            w.focus(&v.appearance.focus);
                                            v.choose_appearance(index, cx);
                                        }))
                                        .child(
                                            div()
                                                .w(px(32.0))
                                                .h(px(18.0))
                                                .flex_shrink_0()
                                                .flex()
                                                .overflow_hidden()
                                                .rounded(px(3.0))
                                                .border_1()
                                                .border_color(theme::edge_hard())
                                                .bg(appearance.swatch())
                                                .justify_end()
                                                .child(
                                                    div()
                                                        .w(px(9.0))
                                                        .h_full()
                                                        .bg(appearance.swatch_accent()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .font_weight(if is_active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(theme::bone())
                                                .child(appearance.label()),
                                        )
                                        .when(is_active, |tile| tile.child(check_mark()))
                                },
                            )),
                    )
                    .into_any_element(),
                settings_section()
                    .border_t_1()
                    .border_color(theme::edge())
                    .pt(px(18.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(8.0))
                            .min_h(px(24.0))
                            .child(section_title("Fonts"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .when(fonts_differ, |bar| {
                                        bar.child(
                                            button(
                                                "settings-sync-agentic-font",
                                                "Use terminal font for chat",
                                                ButtonVariant::Secondary,
                                                24.0,
                                                8.0,
                                                true,
                                            )
                                            .tooltip(text_tooltip(
                                                "Apply the Terminal & Editor font to Agentic Chat",
                                            ))
                                            .on_click(
                                                cx.listener(|v, _, _, cx| {
                                                    v.sync_agentic_to_terminal(cx)
                                                }),
                                            ),
                                        )
                                    })
                                    .when(fonts_modified, |bar| {
                                        bar.child(
                                            button(
                                                "settings-reset-fonts-inline",
                                                "Reset fonts",
                                                ButtonVariant::Quiet,
                                                24.0,
                                                8.0,
                                                true,
                                            )
                                            .on_click(cx.listener(|v, _, _, cx| v.reset_fonts(cx))),
                                        )
                                    }),
                            ),
                    )
                    .child(self.font_row(FontTarget::Terminal, "Terminal & editor", cx))
                    .child(self.font_row(FontTarget::Agentic, "Agent chat", cx))
                    .child(
                        div()
                            .pt(px(4.0))
                            .flex()
                            .flex_wrap()
                            .gap(px(10.0))
                            .child({
                                let lh = term_font.line_height_px();
                                preview(term_font.family, term_font.size, lh, prompt)
                            })
                            .child({
                                let lh = agent_font.line_height_px();
                                agent_preview(agent_font.family, agent_font.size, lh)
                            }),
                    )
                    .into_any_element(),
            ],
        )
    }

    fn agentic_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let instructions = AgentInstructions::global(cx);
        let (global_active, project_active) = instructions.active_summary(self.project.as_deref());
        let scope = self.instructions_scope;
        let has_project = self.project.is_some();
        let project_label = self
            .active_project_name()
            .map(|n| format!("Project · {n}"))
            .unwrap_or_else(|| "Project".to_owned());

        let active_enabled = self.active_instructions_enabled(cx);
        let active_text = self.active_instructions_text(cx);
        let trimmed = active_text.trim();
        let has_text = !trimmed.is_empty();
        let line_count = if active_text.is_empty() {
            0
        } else {
            active_text.lines().count()
        };
        let char_count = active_text.chars().count();
        let file_path = self.active_instructions_path();
        let file_path_display = file_path
            .as_ref()
            .map(|p| SharedString::from(p.to_string_lossy().into_owned()));

        let status_label = if !has_text {
            ("Empty", theme::ash())
        } else if active_enabled {
            ("Active", theme::success())
        } else {
            ("Paused", theme::modified())
        };

        let editor_focused = self
            .instructions_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);

        let scope_tab = |id: &'static str,
                         label: String,
                         selected: bool,
                         enabled: bool,
                         active_dot: bool,
                         target: InstructionScope| {
            div()
                .id(id)
                .h(px(28.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .rounded(px(4.0))
                .text_size(px(12.5))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if !enabled {
                    theme::smoke()
                } else if selected {
                    theme::bone()
                } else {
                    theme::ash()
                })
                .when(selected, |el| el.bg(theme::selection()))
                .when(enabled && !selected, |el| {
                    el.cursor_pointer().hover(|s| s.bg(theme::panel_hover()))
                })
                .when(enabled, |el| {
                    el.tab_index(0)
                        .focus_visible(|s| s.border_1().border_color(theme::focus()))
                })
                .when(!enabled, |el| {
                    el.opacity(0.5).tooltip(text_tooltip(
                        "Open a project to add project-specific Zeod instructions",
                    ))
                })
                .on_click_if(
                    enabled,
                    cx.listener(move |v, _, w, cx| v.select_instruction_scope(target, w, cx)),
                )
                .child(div().max_w(px(180.0)).truncate().child(label))
                .when(active_dot, |el| {
                    el.child(div().size(px(6.0)).rounded_full().bg(theme::success()))
                })
        };

        let provider_row = |id: &'static str,
                            icon: &'static str,
                            name: &'static str,
                            desc: &'static str,
                            provider: Provider| {
            div()
                .id(id)
                .w_full()
                .py(px(5.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .min_w_0()
                        .child(icon_svg(icon, 18.0, theme::bone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(13.0))
                                        .text_color(theme::bone())
                                        .child(name),
                                )
                                .child(detail_text(desc).truncate()),
                        ),
                )
                .child(
                    button(
                        (id, 1usize),
                        "Manage",
                        ButtonVariant::Secondary,
                        26.0,
                        10.0,
                        has_project,
                    )
                    .on_click_if(
                        has_project,
                        cx.listener(move |v, _, w, cx| v.show_capabilities(provider, w, cx)),
                    ),
                )
        };

        self.scrollable_page(
            "settings-agentic",
            vec![
                settings_section()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(220.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(section_title("Agent instructions"))
                                    .child(detail_text(
                                        "Codex and Antigravity use these instructions on the next prompt.",
                                    )),
                            )
                            .child(
                                div()
                                    .id("settings-instructions-precedence")
                                    .text_size(px(12.0))
                                    .text_color(theme::ash())
                                    .tooltip(text_tooltip(
                                        "Repository AGENTS.md takes highest priority, followed by Project Zeod instructions, then Global Zeod instructions.",
                                    ))
                                    .child("Priority: repository, project, global"),
                            ),
                    )
                    // Scope switcher + toggle + file actions
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .p(px(2.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme::edge())
                                    .bg(theme::floor())
                                    .child(scope_tab(
                                        "settings-instructions-scope-global",
                                        "Global".to_owned(),
                                        scope == InstructionScope::Global,
                                        true,
                                        global_active,
                                        InstructionScope::Global,
                                    ))
                                    .child(scope_tab(
                                        "settings-instructions-scope-project",
                                        project_label,
                                        scope == InstructionScope::Project,
                                        has_project,
                                        project_active,
                                        InstructionScope::Project,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(toggle_pill(
                                        "settings-instructions-toggle",
                                        active_enabled,
                                        if active_enabled { "Enabled" } else { "Paused" },
                                        cx.listener(|v, _, _, cx| {
                                            v.toggle_active_instructions_enabled(cx)
                                        }),
                                    ))
                                    .child(
                                        button(
                                            "settings-instructions-open-editor",
                                            "Open in editor",
                                            ButtonVariant::Secondary,
                                            26.0,
                                            9.0,
                                            has_project,
                                        )
                                        .tooltip(text_tooltip(
                                            "Open this AGENTS.md file in a Zeod editor tab",
                                        ))
                                        .on_click_if(
                                            has_project,
                                            cx.listener(|v, _, _, cx| {
                                                v.open_active_instructions_in_editor(cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        icon_button(
                                            "settings-instructions-reveal",
                                            "icons/folder-open.svg",
                                            14.0,
                                            26.0,
                                            file_path.is_some(),
                                        )
                                        .tooltip(text_tooltip("Reveal AGENTS.md in File Explorer"))
                                        .on_click_if(
                                            file_path.is_some(),
                                            cx.listener(|v, _, _, cx| {
                                                v.reveal_active_instructions(cx)
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    // Inline Markdown Editor
                    .child(
                        div()
                            .id("settings-instructions-editor-box")
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if editor_focused {
                                theme::focus()
                            } else {
                                theme::edge()
                            })
                            .bg(theme::floor())
                            .when(!active_enabled, |box_| box_.opacity(0.68))
                            .child(
                                Input::new(&self.instructions_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .h(px(196.0))
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .font_family(theme::mono())
                                    .text_size(px(12.5)),
                            ),
                    )
                    // Instruction status
                    .child(
                        div()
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
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(status_label.1)
                                            .child(status_label.0),
                                    )
                                    .child(detail_text(format!(
                                        "{line_count} lines · {char_count} chars"
                                    )))
                                    .when_some(file_path_display, |row, path| {
                                        row.child(
                                            div()
                                                .id("settings-instructions-file-path")
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(theme::mono())
                                                .text_size(px(10.5))
                                                .text_color(theme::smoke())
                                                .tooltip(text_tooltip(path.clone()))
                                                .child(path),
                                        )
                                    }),
                            )
                            .when(has_text, |row| {
                                row.child(
                                    button(
                                        "settings-instructions-clear",
                                        "Clear",
                                        ButtonVariant::Quiet,
                                        22.0,
                                        8.0,
                                        true,
                                    )
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.clear_active_instructions(w, cx)
                                    })),
                                )
                            }),
                    )
                    .when_some(self.instructions_notice.clone(), |card, msg| {
                        card.child(error_banner(msg))
                    })
                    .into_any_element(),
                settings_section()
                    .border_t_1()
                    .border_color(theme::edge())
                    .pt(px(18.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(section_title("Project capabilities"))
                            .when(!has_project, |el| {
                                el.child(detail_text("Open a project to manage its tools."))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(provider_row(
                                "settings-caps-codex",
                                "icons/codex.svg",
                                "Codex",
                                "MCP, skills, plugins & hooks",
                                Provider::Codex,
                            ))
                            .child(provider_row(
                                "settings-caps-agy",
                                "icons/antigravity.svg",
                                "Antigravity",
                                "MCP, commands, plugins & hooks",
                                Provider::Agy,
                            )),
                    )
                    .into_any_element(),
            ],
        )
    }

    fn workspace_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let directory = ProjectRoot::global(cx).directory.clone();
        let missing = directory.is_some() && self.project_root_exists == Some(false);
        let pending = self.project_root_picker_pending;
        let choose_label = if pending {
            "Opening…"
        } else if directory.is_some() {
            "Change folder…"
        } else {
            "Choose folder…"
        };
        let path_display = directory
            .as_ref()
            .map(|dir| SharedString::from(dir.to_string_lossy().into_owned()));
        let error_message = self.project_root_error.clone().or_else(|| {
            missing.then(|| {
                "This folder could not be found on disk. Choose an existing folder.".to_owned()
            })
        });
        let reveal_path = directory.clone().filter(|_| !missing);
        let example_prefix = directory.as_deref().map(project_root::root_prefix_display);

        self.scrollable_page(
            "settings-workspace",
            vec![
                settings_section()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(section_title("Default shell"))
                            .child(detail_text("Used for new terminals.")),
                    )
                    .child(self.shell_picker(cx))
                    .into_any_element(),
                settings_section()
                    .border_t_1()
                    .border_color(theme::edge())
                    .pt(px(18.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(section_title("Default projects folder"))
                            .child(detail_text(
                                "Create project adds a folder here for each new project.",
                            )),
                    )
                    .child(
                        div()
                            .p(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if error_message.is_some() {
                                theme::error()
                            } else {
                                theme::edge()
                            })
                            .bg(theme::floor())
                            .child(
                                div()
                                    .id("settings-project-root-path")
                                    .flex()
                                    .items_center()
                                    .gap(px(chrome::COMPACT_GAP))
                                    .min_w_0()
                                    .when_some(path_display.clone(), |row, tip| {
                                        row.tooltip(text_tooltip(tip))
                                    })
                                    .child(icon_svg(
                                        "icons/folder.svg",
                                        chrome::ICON_SIZE,
                                        if missing {
                                            theme::error()
                                        } else if directory.is_some() {
                                            theme::bone()
                                        } else {
                                            theme::ash()
                                        },
                                    ))
                                    .child(match path_display {
                                        Some(path) => div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(theme::mono())
                                            .text_color(theme::bone())
                                            .child(path),
                                        None => div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_color(theme::ash())
                                            .child("No default folder selected"),
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(chrome::COMPACT_GAP))
                                    .child(
                                        action_button(
                                            "settings-project-root-choose",
                                            choose_label,
                                            !pending,
                                        )
                                        .debug_selector(|| "settings-project-root-choose".into())
                                        .track_focus(
                                            &self
                                                .project_root_choose_focus
                                                .clone()
                                                .tab_stop(!pending),
                                        )
                                        .on_click_if(
                                            !pending,
                                            cx.listener(|v, _, w, cx| v.choose_project_root(w, cx)),
                                        ),
                                    )
                                    .when_some(reveal_path, |row, dir| {
                                        row.child(
                                            button(
                                                "settings-project-root-reveal",
                                                "Reveal in File Explorer",
                                                ButtonVariant::Quiet,
                                                chrome::CONTROL_HEIGHT,
                                                chrome::CONTROL_INSET,
                                                !pending,
                                            )
                                            .on_click_if(!pending, move |_, _, cx| {
                                                cx.reveal_path(&dir)
                                            }),
                                        )
                                    })
                                    .when(directory.is_some(), |row| {
                                        row.child(
                                            button(
                                                "settings-project-root-clear-inline",
                                                "Clear",
                                                ButtonVariant::Quiet,
                                                chrome::CONTROL_HEIGHT,
                                                10.0,
                                                !pending,
                                            )
                                            .on_click_if(
                                                !pending,
                                                cx.listener(|v, _, _, cx| v.clear_project_root(cx)),
                                            ),
                                        )
                                    }),
                            ),
                    )
                    .when_some(error_message, |card, msg| card.child(error_banner(msg)))
                    .child(match example_prefix {
                        Some(prefix) => div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(detail_text("Example"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .overflow_hidden()
                                    .font_family(theme::mono())
                                    .text_size(px(12.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(theme::ash())
                                            .child(prefix),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::bone())
                                            .child("my-project"),
                                    ),
                            ),
                        None => {
                            div().child(detail_text("Choose a folder to enable Create project."))
                        }
                    })
                    .into_any_element(),
            ],
        )
    }

    fn shell_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.shell_menu_open;
        let current = self.active_shell(TerminalShell::global(cx));
        div()
            .relative()
            .on_children_prepainted(
                cx.processor(|v, b: Vec<Bounds<Pixels>>, _, _| v.shell_bounds = b.first().copied()),
            )
            .child(
                div()
                    .id("settings-shell-trigger")
                    .debug_selector(|| "settings-shell-trigger".into())
                    .track_focus(&self.shell_trigger_focus)
                    .h(px(chrome::CONTROL_HEIGHT))
                    .w_full()
                    .px(px(chrome::COMPACT_GAP + 2.0))
                    .flex()
                    .items_center()
                    .gap(px(chrome::COMPACT_GAP))
                    .rounded(px(chrome::CONTROL_RADIUS))
                    .border_1()
                    .border_color(if open { theme::focus() } else { theme::edge() })
                    .bg(if open {
                        theme::selection()
                    } else {
                        theme::floor()
                    })
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(move |s| {
                        s.bg(if open {
                            theme::selection()
                        } else {
                            theme::panel_hover()
                        })
                    })
                    .focus_visible(|s| s.border_color(theme::focus()))
                    .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                        if matches!(e.keystroke.key.as_str(), "down" | "enter" | "space") {
                            cx.stop_propagation();
                            v.set_shell_menu_open(true, w, cx);
                        }
                    }))
                    .on_click(
                        cx.listener(|v, _, w, cx| v.set_shell_menu_open(!v.shell_menu_open, w, cx)),
                    )
                    .child(shell_row_content(current.label, current.detail))
                    .child(icon_svg(
                        if open {
                            "icons/chevron-up.svg"
                        } else {
                            "icons/chevron-down.svg"
                        },
                        12.0,
                        theme::ash(),
                    )),
            )
    }

    fn shell_menu(&self, width: f32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_idx = self.shell_index(TerminalShell::global(cx));
        let list_focused = self.shell.focus.is_focused(window);
        div()
            .id("settings-shell-menu")
            .debug_selector(|| "settings-shell-menu".into())
            .track_focus(&self.shell.focus)
            .track_scroll(&self.shell.scroll)
            .occlude()
            .w(px(width))
            .max_h(px(220.0))
            .overflow_y_scroll()
            .p(px(chrome::MENU_INSET))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .rounded(px(6.0))
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge_hard())
            .font_family(chrome::CHROME_FONT)
            .text_size(px(chrome::CONTROL_TEXT_SIZE))
            .line_height(px(chrome::CONTROL_LINE_HEIGHT))
            .text_color(theme::bone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|v, e: &gpui::MouseDownEvent, w, cx| {
                if v.shell_menu_open && !v.shell_bounds.is_some_and(|b| b.contains(&e.position)) {
                    v.shell_menu_dismissed = true;
                    let weak = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |v, _| v.shell_menu_dismissed = false);
                    });
                    v.set_shell_menu_open(false, w, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| v.on_shell_menu_key(e, w, cx)))
            .children(self.shells.iter().enumerate().map(|(index, choice)| {
                selector_row(
                    ("settings-shell-option", index),
                    self.shell.cursor == index,
                    list_focused,
                    active_idx == Some(index),
                    cx.listener(move |v, _, w, cx| v.choose_shell(index, w, cx)),
                    shell_row_content(choice.label.clone(), choice.detail.clone()),
                )
                .debug_selector(move || format!("settings-shell-option-{index}"))
                .h(px(chrome::OPTION_ROW_HEIGHT))
                .px(px(chrome::COMPACT_GAP))
                .rounded(px(chrome::CONTROL_RADIUS))
            }))
    }

    fn keyboard_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_focused = self.shortcut.focus.is_focused(window);
        let visible = self.filtered_shortcuts();
        let customized_count = {
            let km = Keymap::global(cx);
            Shortcut::ALL
                .into_iter()
                .filter(|s| km.is_customized(*s))
                .count()
        };

        let mut rows = Vec::with_capacity(visible.len() + 3);
        let mut prev_group = None;
        for (visible_idx, &(all_idx, shortcut)) in visible.iter().enumerate() {
            if prev_group != Some(shortcut.group()) {
                prev_group = Some(shortcut.group());
                rows.push(
                    div()
                        .id(("settings-group", all_idx))
                        .h(px(32.0))
                        .px(px(chrome::COMPACT_GAP))
                        .pt(px(6.0))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(theme::edge())
                        .font_family(chrome::HEADING_FONT)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(17.0))
                        .text_color(theme::bone())
                        .child(shortcut.group().label())
                        .into_any_element(),
                );
            }
            rows.push(
                self.shortcut_row(visible_idx, all_idx, shortcut, list_focused, cx)
                    .into_any_element(),
            );
        }

        div()
            .id("settings-keyboard")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(22.0))
            .py(px(14.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.shortcut_filter)
                                .h(px(30.0))
                                .font_family(chrome::CHROME_FONT)
                                .text_size(px(12.5))
                                .cleanable(true)
                                .prefix(icon_svg("icons/search.svg", 14.0, theme::ash())),
                        ),
                    )
                    .when(customized_count > 0, |bar| {
                        bar.child(detail_text(format!("{customized_count} customized")))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(30.0))
                            .px(px(12.0))
                            .pr(px(chrome::SCROLLBAR_GUTTER + 12.0))
                            .flex()
                            .items_center()
                            .gap(px(chrome::GAP))
                            .bg(theme::chrome())
                            .border_b_1()
                            .border_color(theme::edge())
                            .child(div().flex_1().child(section_label("Action")))
                            .child(
                                div()
                                    .w(px(CHIP_COLUMN_WIDTH))
                                    .flex_shrink_0()
                                    .child(section_label("Shortcut")),
                            )
                            .child(
                                div()
                                    .w(px(ROW_BUTTON_WIDTH * 2.0 + chrome::COMPACT_GAP))
                                    .flex_shrink_0(),
                            ),
                    )
                    .child(if visible.is_empty() {
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .p(px(24.0))
                            .child(detail_text(format!(
                                "No shortcuts match “{}”.",
                                self.shortcut_query
                            )))
                            .child(
                                button(
                                    "settings-shortcut-clear-filter",
                                    "Clear filter",
                                    ButtonVariant::Secondary,
                                    26.0,
                                    10.0,
                                    true,
                                )
                                .on_click(cx.listener(
                                    |v, _, w, cx| {
                                        v.shortcut_filter
                                            .update(cx, |i, cx| i.set_value("", w, cx));
                                    },
                                )),
                            )
                            .into_any_element()
                    } else {
                        scrollable_box(
                            "settings-shortcuts",
                            &self.shortcut,
                            gpui::rgba(0),
                            cx.listener(|v, e: &KeyDownEvent, _, cx| v.on_shortcut_key(e, cx)),
                            rows,
                        )
                        .into_any_element()
                    }),
            )
    }

    fn shortcut_row(
        &self,
        visible_idx: usize,
        all_idx: usize,
        shortcut: Shortcut,
        list_focused: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let recording = self.recording == Some(shortcut);
        let selected = self.shortcut.cursor == visible_idx;
        let (customized, override_hint) = {
            let km = Keymap::global(cx);
            let custom = km.is_customized(shortcut);
            (custom, custom.then(|| km.hint(shortcut)))
        };
        let chips = if recording {
            capture_field().into_any_element()
        } else {
            let row = div()
                .w(px(CHIP_COLUMN_WIDTH))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(chrome::SMALL_GAP));
            match override_hint {
                Some(hint) => row.child(key_chip(hint, true)),
                None => row.children(
                    DEFAULT_CHIPS[all_idx]
                        .iter()
                        .cloned()
                        .map(|c| key_chip(c, false)),
                ),
            }
            .into_any_element()
        };
        div()
            .id(("settings-shortcut", all_idx))
            .relative()
            .min_h(px(chrome::SHORTCUT_ROW_HEIGHT))
            .pl(px(12.0))
            .pr(px(chrome::SCROLLBAR_GUTTER + 12.0))
            .py(px(chrome::SMALL_GAP / 2.0))
            .flex()
            .flex_col()
            .justify_center()
            .border_b_1()
            .border_color(theme::edge_soft())
            .cursor_pointer()
            .when(selected, |r| r.bg(theme::selection()))
            .when(!selected, |r| r.hover(|s| s.bg(theme::panel_hover())))
            .on_click(cx.listener(move |v, _, w, cx| {
                if v.recording.is_some() {
                    v.stop_recording();
                }
                w.focus(&v.shortcut.focus);
                v.shortcut.cursor = visible_idx;
                cx.notify();
            }))
            .when(selected && list_focused, |r| r.child(focus_bar()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(chrome::GAP))
                    .child(div().flex_1().min_w_0().truncate().child(shortcut.label()))
                    .child(chips)
                    .child(
                        row_button(
                            ("shortcut-change", all_idx),
                            if recording { "Cancel" } else { "Change" },
                        )
                        .tooltip(lazy_tooltip(move || {
                            if recording {
                                SharedString::new_static("Stop recording · Esc")
                            } else {
                                SharedString::from(format!("Change “{}”", shortcut.label()))
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            cx.stop_propagation();
                            w.focus(&v.shortcut.focus);
                            v.toggle_recording_shortcut(shortcut, visible_idx, cx);
                        })),
                    )
                    .child(div().w(px(ROW_BUTTON_WIDTH)).flex_shrink_0().when(
                        customized,
                        |slot| {
                            slot.child(
                                row_button(("shortcut-reset", all_idx), "Reset")
                                    .tooltip(lazy_tooltip(move || {
                                        SharedString::from(format!(
                                            "Restore {}",
                                            shortcut.default_hint()
                                        ))
                                    }))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        cx.stop_propagation();
                                        w.focus(&v.shortcut.focus);
                                        v.reset_shortcut_item(shortcut, visible_idx, cx);
                                    })),
                            )
                        },
                    )),
            )
            .when_some(
                self.rejection.as_ref().filter(|_| recording).cloned(),
                |row, msg| row.child(error_banner(msg).mt(px(4.0))),
            )
    }

    fn scrollable_page(&self, id: &'static str, children: Vec<AnyElement>) -> Div {
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id(id)
                    .absolute()
                    .inset_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.content_scroll)
                    .px(px(22.0))
                    .py(px(16.0))
                    .pr(px(22.0 + chrome::SCROLLBAR_GUTTER))
                    .flex()
                    .flex_col()
                    .gap(px(20.0))
                    .children(children),
            )
            .child(div().absolute().inset_0().child(
                Scrollbar::vertical(&self.content_scroll).scrollbar_show(ScrollbarShow::Always),
            ))
    }

    fn footer(&self, resettable: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let can_close = !self.project_root_picker_pending;
        let (reset_label, hint_text) = match self.tab {
            SettingsTab::Appearance => ("Reset appearance", "Changes apply immediately."),
            SettingsTab::Agentic => (
                match self.instructions_scope {
                    InstructionScope::Global => "Reset global",
                    InstructionScope::Project => "Reset project",
                },
                "Saved in Zeod’s config folder.",
            ),
            SettingsTab::Workspace => ("Reset workspace", "Applies to new terminals and projects."),
            SettingsTab::Keyboard => (
                "Reset all shortcuts",
                "↑ ↓ select · Enter change · Delete reset",
            ),
        };
        let tab = self.tab;
        div()
            .h(px(50.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(chrome::GAP))
            .px(px(22.0))
            .border_t_1()
            .border_color(theme::edge())
            .child(
                action_button("settings-reset", reset_label, resettable).on_click_if(
                    resettable,
                    cx.listener(move |v, _, w, cx| match tab {
                        SettingsTab::Appearance => {
                            v.reset_appearance_tab(cx);
                            w.focus(&v.appearance.focus);
                        }
                        SettingsTab::Agentic => {
                            v.reset_all_instructions(w, cx);
                        }
                        SettingsTab::Workspace => {
                            v.reset_workspace_tab(cx);
                            w.focus(&v.project_root_choose_focus);
                        }
                        SettingsTab::Keyboard => {
                            v.stop_recording();
                            cx.emit(SettingsEvent::AllShortcutsReset);
                            w.focus(&v.shortcut.focus);
                            cx.notify();
                        }
                    }),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .text_color(theme::ash())
                    .child(hint_text),
            )
            .child(
                button(
                    "settings-done",
                    "Done",
                    ButtonVariant::Primary,
                    chrome::CONTROL_HEIGHT,
                    chrome::CONTROL_INSET + 4.0,
                    can_close,
                )
                .font_weight(FontWeight::SEMIBOLD)
                .track_focus(&self.last_stop.clone().tab_stop(can_close))
                .on_click_if(
                    can_close,
                    cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed)),
                ),
            )
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp = window.viewport_size();
        let width =
            chrome::DIALOG_WIDTH.min((f32::from(vp.width) - chrome::DIALOG_MARGIN).max(460.0));
        let height = chrome::DIALOG_HEIGHT
            .min((f32::from(vp.height) - chrome::DIALOG_MARGIN * 1.5).max(360.0));
        let (body, resettable, open_shell_menu, open_font_menu) = match self.tab {
            SettingsTab::Appearance => (
                self.appearance_tab(width, window, cx).into_any_element(),
                theme::appearance() != theme::Appearance::default()
                    || !TerminalFont::global(cx).is_default()
                    || AgentFont::global(cx) != AgentFont::defaults(),
                false,
                self.font_menu_open,
            ),
            SettingsTab::Agentic => {
                let resettable = !self.active_instructions_enabled(cx)
                    || !self.active_instructions_text(cx).trim().is_empty();
                (
                    self.agentic_tab(window, cx).into_any_element(),
                    resettable,
                    false,
                    None,
                )
            }
            SettingsTab::Workspace => (
                self.workspace_tab(cx).into_any_element(),
                (!TerminalShell::global(cx).is_default() || !ProjectRoot::global(cx).is_default())
                    && !self.project_root_picker_pending,
                self.shell_menu_open,
                None,
            ),
            SettingsTab::Keyboard => (
                self.keyboard_tab(window, cx).into_any_element(),
                Keymap::global(cx).has_customizations(),
                false,
                None,
            ),
        };
        div()
            .id("settings-scrim")
            .key_context(DIALOG_CONTEXT)
            .track_focus(&self.focus)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::scrim())
            .occlude()
            .on_action(
                cx.listener(|v, _: &FocusNextControl, w, cx| v.step_dialog_focus(true, w, cx)),
            )
            .on_action(
                cx.listener(|v, _: &FocusPrevControl, w, cx| v.step_dialog_focus(false, w, cx)),
            )
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| v.on_dialog_key(e, w, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    if v.project_root_picker_pending {
                        return;
                    }
                    if v.font_menu_open.is_some() || std::mem::take(&mut v.font_menu_dismissed) {
                        if v.font_menu_open.is_some() {
                            v.set_font_menu_open(None, w, cx);
                        }
                        return;
                    }
                    if v.shell_menu_open || std::mem::take(&mut v.shell_menu_dismissed) {
                        if v.shell_menu_open {
                            v.set_shell_menu_open(false, w, cx);
                        }
                        return;
                    }
                    if v.recording.is_some() {
                        v.stop_recording();
                        cx.notify();
                    } else {
                        cx.emit(SettingsEvent::Closed);
                    }
                }),
            )
            .child(
                div()
                    .id("settings-dialog")
                    .w(px(width))
                    .h(px(height))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(theme::canvas())
                    .border_1()
                    .border_color(theme::edge_hard())
                    .rounded(px(8.0))
                    .shadow_lg()
                    .font_family(chrome::CHROME_FONT)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(chrome::CONTROL_TEXT_SIZE))
                    .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                    .text_color(theme::bone())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, _, cx| {
                            if v.recording.is_some() {
                                v.stop_recording();
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(self.header(cx))
                    .child(body)
                    .child(self.footer(resettable, cx)),
            )
            // Sibling rather than nested `deferred(...)`: SettingsPanel renders inside
            // TerminalManager's deferred layer, and GPUI 0.2.2 panics on nested `defer_draw`.
            .when_some(self.capabilities.as_ref(), |el, (sheet, _)| {
                el.child(sheet.clone())
            })
            .when(open_shell_menu, |scrim| {
                let menu_width = self
                    .shell_bounds
                    .map_or(320.0, |b| f32::from(b.size.width))
                    .max(240.0);
                let mut popup = anchored().snap_to_window_with_margin(px(chrome::GAP));
                if let Some(b) = self.shell_bounds {
                    popup = popup.position(point(b.left(), b.bottom() + px(chrome::MENU_GAP)));
                }
                scrim.child(popup.child(self.shell_menu(menu_width, window, cx)))
            })
            .when_some(open_font_menu, |scrim, target| {
                let bounds = match target {
                    FontTarget::Terminal => self.terminal_font_bounds,
                    FontTarget::Agentic => self.agent_font_bounds,
                };
                let menu_width = bounds.map_or(240.0, |b| f32::from(b.size.width)).max(220.0);
                let mut popup = anchored().snap_to_window_with_margin(px(chrome::GAP));
                if let Some(b) = bounds {
                    popup = popup.position(point(b.left(), b.bottom() + px(chrome::MENU_GAP)));
                }
                scrim.child(popup.child(self.font_menu(target, menu_width, window, cx)))
            })
    }
}

fn filtered_child_index(visible: &[(usize, Shortcut)], cursor: usize) -> usize {
    let mut group_headers = 0usize;
    let mut prev_group = None;
    for &(_, shortcut) in visible.iter().take(cursor + 1) {
        if prev_group != Some(shortcut.group()) {
            prev_group = Some(shortcut.group());
            group_headers += 1;
        }
    }
    cursor + group_headers
}

fn settings_section() -> Div {
    div().flex().flex_col().flex_shrink_0().gap(px(12.0))
}

fn section_title(text: &'static str) -> Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(14.0))
        .line_height(px(19.0))
        .text_color(theme::bone())
        .child(text)
}

fn section_label(text: &'static str) -> Div {
    detail_text(text).font_weight(FontWeight::SEMIBOLD)
}

fn error_banner(msg: impl Into<SharedString>) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(chrome::CONTROL_RADIUS))
        .bg(theme::error_wash())
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .text_color(theme::error())
        .child(msg.into())
}

fn toggle_pill(
    id: &'static str,
    enabled: bool,
    label: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(7.0))
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(if enabled {
            theme::focus()
        } else {
            theme::edge()
        })
        .bg(if enabled {
            theme::selection()
        } else {
            theme::floor()
        })
        .tab_index(0)
        .cursor_pointer()
        .hover(|s| s.bg(theme::panel_hover()))
        .focus_visible(|s| s.border_color(theme::focus()))
        .on_click(on_click)
        .child(
            div()
                .w(px(24.0))
                .h(px(14.0))
                .p(px(2.0))
                .rounded_full()
                .flex()
                .items_center()
                .when(enabled, |track| track.justify_end().bg(theme::focus()))
                .when(!enabled, |track| track.justify_start().bg(theme::edge()))
                .child(div().size(px(10.0)).rounded_full().bg(if enabled {
                    theme::on_accent()
                } else {
                    theme::bone_dim()
                })),
        )
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if enabled { theme::bone() } else { theme::ash() })
                .child(label),
        )
}

fn scrollable_box<I: IntoIterator<Item = E>, E: IntoElement>(
    id: &'static str,
    list: &ListState,
    border: Rgba,
    on_key: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    rows: I,
) -> Div {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .id(id)
                .track_focus(&list.focus)
                .tab_index(0)
                .absolute()
                .inset_0()
                .overflow_y_scroll()
                .track_scroll(&list.scroll)
                .border_1()
                .border_color(border)
                .rounded(px(chrome::CONTROL_RADIUS))
                .focus_visible(|s| s.border_color(theme::focus()))
                .on_key_down(on_key)
                .children(rows),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .child(Scrollbar::vertical(&list.scroll).scrollbar_show(ScrollbarShow::Always)),
        )
}

fn selector_row(
    id: (&'static str, usize),
    cursor: bool,
    list_focused: bool,
    current: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    content: impl IntoElement,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(px(chrome::FONT_ROW_HEIGHT))
        .pl(px(chrome::COMPACT_GAP))
        .pr(px(chrome::SCROLLBAR_GUTTER))
        .flex()
        .items_center()
        .gap(px(chrome::COMPACT_GAP))
        .cursor_pointer()
        .when(cursor, |r| r.bg(theme::selection()))
        .when(!cursor, |r| r.hover(|s| s.bg(theme::panel_hover())))
        .on_click(on_click)
        .when(cursor && list_focused, |r| r.child(focus_bar()))
        .child(content)
        .child(
            div()
                .w(px(chrome::ICON_SIZE))
                .flex_shrink_0()
                .text_color(theme::focus())
                .when(current, |m| m.child(check_mark())),
        )
}

fn shell_row_content(label: String, detail: String) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(chrome::COMPACT_GAP))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when(!detail.is_empty(), |r| {
            r.child(
                detail_text(detail)
                    .flex_shrink_0()
                    .font_family(theme::mono()),
            )
        })
}

fn key_chip(text: SharedString, customized: bool) -> Div {
    div()
        .h(px(24.0))
        .px(px(chrome::COMPACT_GAP))
        .flex()
        .items_center()
        .flex_shrink_0()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(if customized {
            theme::focus()
        } else {
            theme::edge_hard()
        })
        .bg(theme::panel_lift())
        .font_family(theme::mono())
        .text_size(px(12.0))
        .text_color(theme::bone())
        .child(text)
}

/// Stands in for the chips while a new chord is being recorded.
fn capture_field() -> Div {
    div()
        .w(px(CHIP_COLUMN_WIDTH))
        .h(px(24.0))
        .px(px(chrome::COMPACT_GAP))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(chrome::SMALL_GAP))
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(theme::focus())
        .bg(theme::canvas())
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(12.0))
        .text_color(theme::focus())
        .font_weight(FontWeight::MEDIUM)
        .child("Press shortcut")
        .child(div().text_color(theme::ash()).child("Esc cancels"))
}

/// Mouse-first row action; the row's list owns keyboard access to Change and Reset.
fn row_button(id: (&'static str, usize), label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(ROW_BUTTON_WIDTH))
        .h(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(theme::edge())
        .text_size(px(12.0))
        .text_color(theme::bone_dim())
        .cursor_pointer()
        .hover(|s| s.bg(theme::panel_lift()))
        .active(|s| s.bg(theme::selection()))
        .child(label)
}

/// Sample terminal output in the chosen monospace font.
fn preview(
    family: SharedString,
    size: f32,
    line_height_px: f32,
    prompt: &'static str,
) -> impl IntoElement {
    div()
        .id("settings-preview-terminal")
        .flex_1()
        .min_w(px(280.0))
        .h(px(94.0))
        .p(px(10.0))
        .overflow_hidden()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme::edge_soft())
        .bg(theme::floor())
        .font_family(family)
        .text_size(theme::text_size(size))
        .line_height(px(line_height_px))
        .text_color(theme::bone_dim())
        .whitespace_nowrap()
        .child(
            div()
                .flex()
                .child(div().text_color(theme::focus()).child(prompt))
                .child("cargo test"),
        )
        .child(
            div()
                .text_color(theme::success())
                .child("ok. 128 passed; 0 failed"),
        )
        .child("0O 1lI |! {} [] () => !=")
}

/// Sample agent conversation snippet in the chosen chat font.
fn agent_preview(family: SharedString, size: f32, line_height_px: f32) -> impl IntoElement {
    div()
        .id("settings-preview-agentic")
        .flex_1()
        .min_w(px(280.0))
        .h(px(94.0))
        .p(px(10.0))
        .overflow_hidden()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme::edge_soft())
        .bg(theme::floor())
        .font_family(family)
        .text_size(px(size))
        .line_height(px(line_height_px))
        .text_color(theme::bone())
        .child(div().text_color(theme::ash()).child("What changed?"))
        .child("The tests passed. I updated the parser and added two cases.")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Entity, TestAppContext, deferred};

    use super::*;
    use crate::services::test_support::TestDir;

    struct Host {
        panel: Entity<SettingsPanel>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(deferred(self.panel.clone()).with_priority(2))
        }
    }

    fn open_settings(
        tab: SettingsTab,
        project: Option<PathBuf>,
        config_dir: PathBuf,
        cx: &mut TestAppContext,
    ) -> (
        Entity<SettingsPanel>,
        Rc<RefCell<Vec<SettingsEvent>>>,
        &mut gpui::VisualTestContext,
    ) {
        let events: Rc<RefCell<Vec<SettingsEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&events);
        cx.update(gpui_component::init);
        cx.update(SettingsPanel::bind_keys);
        let slot: Rc<RefCell<Option<Entity<SettingsPanel>>>> = Rc::new(RefCell::new(None));
        let slot_init = Rc::clone(&slot);
        let (_, vcx) = cx.add_window_view(move |window, cx| {
            let panel = cx.new(|cx| SettingsPanel::new(tab, project, config_dir, window, cx));
            cx.subscribe(&panel, move |_, _, ev, cx| {
                if let SettingsEvent::InstructionsChanged(next) = ev {
                    cx.set_global(next.clone());
                }
                recorded.borrow_mut().push(ev.clone());
            })
            .detach();
            window.focus(panel.read(cx).initial_focus());
            *slot_init.borrow_mut() = Some(panel.clone());
            let host = cx.new(|_| Host { panel });
            gpui_component::Root::new(host, window, cx)
        });
        let panel = slot.borrow().clone().unwrap();
        (panel, events, vcx)
    }

    #[gpui::test]
    async fn settings_theme_navigation_follows_grid_width(cx: &mut TestAppContext) {
        let dir = TestDir::new("settings-grid");
        let (panel, _events, vcx) = open_settings(SettingsTab::Appearance, None, dir.0.clone(), cx);
        vcx.run_until_parked();
        vcx.update_window_entity(&panel, |p, w, _| w.focus(&p.appearance.focus));
        vcx.simulate_keystrokes("home down");
        vcx.run_until_parked();
        vcx.update_window_entity(&panel, |p, w, _| {
            let width = f32::from(w.viewport_size().width) - chrome::DIALOG_MARGIN;
            assert_eq!(p.appearance.cursor, theme_columns(width));
        });
        assert_eq!(theme_columns(460.0), 3);
        assert_eq!(theme_columns(chrome::DIALOG_WIDTH), 4);
    }

    #[gpui::test]
    async fn settings_tab_and_shift_tab_reach_lists_and_buttons_and_wrap(cx: &mut TestAppContext) {
        let dir = TestDir::new("settings-nav");
        let (panel, _events, vcx) = open_settings(SettingsTab::Keyboard, None, dir.0.clone(), cx);
        vcx.run_until_parked();

        let mut saw_close = false;
        let mut saw_shortcuts = false;
        let mut saw_done = false;
        for _ in 0..24 {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            vcx.update_window_entity(&panel, |p, w, _| {
                saw_close |= p.first_stop.is_focused(w);
                saw_shortcuts |= p.shortcut.focus.is_focused(w);
                saw_done |= p.last_stop.is_focused(w);
            });
        }
        assert!(saw_close, "Close button must be reachable via Tab");
        assert!(saw_shortcuts, "Shortcut list must be reachable via Tab");
        assert!(saw_done, "Done button must be reachable via Tab");

        vcx.update_window_entity(&panel, |p, w, _| w.focus(&p.first_stop));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        vcx.update_window_entity(&panel, |p, w, cx| {
            assert!(p.focus.contains_focused(w, cx));
            assert!(p.last_stop.is_focused(w));
        });
    }

    #[gpui::test]
    async fn settings_shortcut_recording_stops_on_reset_and_shell_trigger_opens_cleanly(
        cx: &mut TestAppContext,
    ) {
        let dir = TestDir::new("settings-shell");
        let (panel, events, vcx) = open_settings(SettingsTab::Keyboard, None, dir.0.clone(), cx);
        vcx.run_until_parked();

        vcx.update_entity(&panel, |p, cx| {
            p.start_recording(Shortcut::AddProject, cx);
            assert_eq!(p.recording, Some(Shortcut::AddProject));
            p.reset_shortcut_item(Shortcut::ALL[1], 1, cx);
            assert!(p.recording.is_none());
            assert!(p._recorder.is_none());
        });

        vcx.update_entity(&panel, |p, cx| {
            p.select_tab(SettingsTab::Workspace, cx);
        });
        vcx.run_until_parked();
        vcx.update_window_entity(&panel, |p, w, cx| {
            w.focus(&p.shell_trigger_focus);
            cx.notify();
        });
        vcx.run_until_parked();
        let enter = Keystroke::parse("enter").unwrap();
        vcx.simulate_event(KeyDownEvent {
            keystroke: enter.clone(),
            is_held: false,
        });
        vcx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
        vcx.run_until_parked();
        vcx.read_entity(&panel, |p, _| {
            assert!(p.shell_menu_open);
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&panel, |p, _| {
            assert!(!p.shell_menu_open);
        });
        assert!(events.borrow().is_empty());
    }

    #[gpui::test]
    async fn settings_agentic_instructions_switch_between_global_and_project_scopes(
        cx: &mut TestAppContext,
    ) {
        let dir = TestDir::new("settings-agents-md");
        let project = dir.join("demo-repo");
        let (panel, events, vcx) = open_settings(
            SettingsTab::Agentic,
            Some(project.clone()),
            dir.0.clone(),
            cx,
        );
        vcx.run_until_parked();

        vcx.update_window_entity(&panel, |p, w, cx| {
            p.instructions_input
                .update(cx, |i, cx| i.set_value("Global rule", w, cx));
        });
        vcx.run_until_parked();

        vcx.update_window_entity(&panel, |p, w, cx| {
            p.select_instruction_scope(InstructionScope::Project, w, cx);
            assert_eq!(p.instructions_input.read(cx).value().as_str(), "");
            p.instructions_input
                .update(cx, |i, cx| i.set_value("Project rule", w, cx));
        });
        vcx.run_until_parked();

        vcx.update_window_entity(&panel, |p, w, cx| {
            p.select_instruction_scope(InstructionScope::Global, w, cx);
            assert_eq!(
                p.instructions_input.read(cx).value().as_str(),
                "Global rule"
            );
        });

        let emitted = events.borrow();
        let last = emitted
            .iter()
            .rev()
            .find_map(|ev| match ev {
                SettingsEvent::InstructionsChanged(state) => Some(state),
                _ => None,
            })
            .expect("expected InstructionsChanged event");
        assert_eq!(last.global_text, "Global rule");
        assert_eq!(last.project_text(&project), "Project rule");
    }
}
