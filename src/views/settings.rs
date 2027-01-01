//! Settings dialog for the terminal, agents, projects folder, appearance, and keyboard shortcuts.
//!
//! Choices apply immediately. The dialog only reports them as events; the
//! manager owns persistence and rebinding so a failed save never blocks typing.

use std::borrow::Cow;
use std::sync::LazyLock;

use gpui::{
    App, Bounds, Context, Div, EventEmitter, FocusHandle, FontWeight, IntoElement, KeyBinding,
    KeyDownEvent, Keystroke, MouseButton, PathPromptOptions, Pixels, Render, Rgba, ScrollHandle,
    SharedString, Stateful, Subscription, Task, Window, actions, anchored, div, point, prelude::*,
    px,
};
use gpui_component::scroll::{Scrollbar, ScrollbarShow};

use super::controls::{
    ButtonVariant, FocusVisible, OnClickIf, action_button, button, check_mark, detail_text,
    focus_bar, hover_label, icon_button, icon_svg, lazy_tooltip, text_tooltip,
};
use crate::fonts;
use crate::services::keymap::{self, Keymap, Shortcut};
use crate::services::paths;
use crate::services::project_root::{self, ProjectRoot};
use crate::services::terminal_font::{AgentFont, TerminalFont};
use crate::services::terminal_shell::{self, ShellChoice, TerminalShell};
use crate::theme::{self, terminal_manager as chrome};

actions!(settings, [FocusNextControl, FocusPrevControl]);

const DIALOG_CONTEXT: &str = "SettingsDialog";
const CHIP_COLUMN_WIDTH: f32 = 236.0;
const ROW_BUTTON_WIDTH: f32 = 60.0;
const _: () = assert!(theme::Appearance::ALL.len() == 11);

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
    ShellChanged(TerminalShell),
    ProjectRootChanged(ProjectRoot),
    ShortcutChanged(Shortcut, Keystroke),
    ShortcutReset(Shortcut),
    AllShortcutsReset,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    Terminal,
    Agentic,
    Projects,
    Appearance,
    Keyboard,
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

struct StepSpec {
    title: &'static str,
    range: &'static str,
    down: (&'static str, &'static str, bool),
    up: (&'static str, &'static str, bool),
    step: fn(&TerminalFont, i8) -> Option<TerminalFont>,
}

pub(crate) struct SettingsPanel {
    pub(super) project: Option<std::path::PathBuf>,
    capabilities: super::capabilities::Overlay,
    tab: SettingsTab,
    families: Cow<'static, [SharedString]>,
    family_hint: SharedString,
    family: ListState,
    shells: Vec<ShellChoice>,
    shell_menu_open: bool,
    shell_menu_dismissed: bool,
    shell: ListState,
    shell_bounds: Option<Bounds<Pixels>>,
    appearance: ListState,
    shortcut: ListState,
    recording: Option<Shortcut>,
    rejection: Option<String>,
    focus: FocusHandle,
    first_stop: FocusHandle,
    last_stop: FocusHandle,
    shell_trigger_focus: FocusHandle,
    project_root_choose_focus: FocusHandle,
    project_root_picker_pending: bool,
    project_root_error: Option<String>,
    project_root_exists: Option<bool>,
    _project_root_check: Option<Task<()>>,
    _recorder: Option<Subscription>,
    _shell_discovery: Task<()>,
    _observers: [Subscription; 5],
}

impl EventEmitter<SettingsEvent> for SettingsPanel {}

impl SettingsPanel {
    fn font(tab: SettingsTab, cx: &App) -> &TerminalFont {
        if tab == SettingsTab::Agentic {
            AgentFont::global(cx)
        } else {
            TerminalFont::global(cx)
        }
    }

    fn font_changed(&self, font: TerminalFont) -> SettingsEvent {
        if self.tab == SettingsTab::Agentic {
            SettingsEvent::AgentFontChanged(font)
        } else {
            SettingsEvent::FontChanged(font)
        }
    }

    fn font_choices(
        tab: SettingsTab,
        cx: &App,
    ) -> (Cow<'static, [SharedString]>, SharedString, usize) {
        let base = if tab == SettingsTab::Agentic {
            fonts::agent_families(cx)
        } else {
            fonts::terminal_families(cx)
        };
        let current = &Self::font(tab, cx).family;
        let (families, family_cursor) = match base.iter().position(|f| f == current) {
            Some(pos) => (Cow::Borrowed(base), pos),
            None => {
                let mut list = base.to_vec();
                list.push(current.clone());
                let pos = list.len() - 1;
                (Cow::Owned(list), pos)
            }
        };
        let family_hint = if families.len() == 1 {
            SharedString::new_static(
                "Only IBM Plex Mono was found. Installed monospace fonts appear here.",
            )
        } else {
            SharedString::from(format!(
                "{} fonts · ↑ ↓ then Enter to choose",
                families.len()
            ))
        };

        (families, family_hint, family_cursor)
    }

    pub(crate) fn new(tab: SettingsTab, cx: &mut Context<Self>) -> Self {
        let (families, family_hint, family_cursor) = Self::font_choices(tab, cx);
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
        let mut panel = Self {
            project: None,
            capabilities: None,
            tab,
            families,
            family_hint,
            family: ListState::new(family_cursor, true, cx),
            shells,
            shell_menu_open: false,
            shell_menu_dismissed: false,
            shell: ListState::new(shell_cursor, false, cx),
            shell_bounds: None,
            appearance: ListState::new(appearance_cursor, true, cx),
            shortcut: ListState::new(0, true, cx),
            recording: None,
            rejection: None,
            focus: cx.focus_handle(),
            first_stop: cx.focus_handle().tab_stop(true),
            last_stop: cx.focus_handle().tab_stop(true),
            shell_trigger_focus: cx.focus_handle().tab_stop(true),
            project_root_choose_focus: cx.focus_handle().tab_stop(true),
            project_root_picker_pending: false,
            project_root_error: None,
            project_root_exists: None,
            _project_root_check: None,
            _recorder: None,
            _shell_discovery: shell_discovery,
            _observers: [
                cx.observe_global::<Keymap>(|_, cx| cx.notify()),
                cx.observe_global::<AgentFont>(|_, cx| cx.notify()),
                cx.observe_global::<TerminalFont>(|_, cx| cx.notify()),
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
        if self.tab == SettingsTab::Projects {
            &self.project_root_choose_focus
        } else {
            &self.focus
        }
    }

    pub(crate) fn picker_pending(&self) -> bool {
        self.project_root_picker_pending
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
        self.tab = tab;
        match tab {
            SettingsTab::Terminal | SettingsTab::Agentic => {
                (self.families, self.family_hint, self.family.cursor) = Self::font_choices(tab, cx);
                self.family.scroll_to_cursor();
            }
            SettingsTab::Projects => self.refresh_project_root_status(cx),
            SettingsTab::Appearance => self.appearance.scroll_to_cursor(),
            SettingsTab::Keyboard => self
                .shortcut
                .scroll
                .scroll_to_item(shortcut_child_index(self.shortcut.cursor)),
        }
        cx.notify();
    }

    fn choose_family(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(family) = self.families.get(index).cloned() else {
            return;
        };
        self.family.cursor = index;
        let font = Self::font(self.tab, cx);
        if font.family != family {
            cx.emit(self.font_changed(font.with_family(family)));
        }
        cx.notify();
    }

    fn step_font(
        &mut self,
        step: fn(&TerminalFont, i8) -> Option<TerminalFont>,
        dir: i8,
        cx: &mut Context<Self>,
    ) {
        if let Some(font) = step(Self::font(self.tab, cx), dir) {
            cx.emit(self.font_changed(font));
        }
    }

    fn reset_font_tab(&mut self, cx: &mut Context<Self>) {
        self.shell_menu_open = false;
        let font = if self.tab == SettingsTab::Agentic {
            AgentFont::defaults().clone()
        } else {
            TerminalFont::default()
        };
        if *Self::font(self.tab, cx) != font {
            self.family.cursor = self
                .families
                .iter()
                .position(|f| *f == font.family)
                .unwrap_or(0);
            self.family.scroll_to_cursor();
            cx.emit(self.font_changed(font));
        }
        if self.tab == SettingsTab::Agentic {
            cx.notify();
            return;
        }
        let shell = TerminalShell::default();
        if !TerminalShell::global(cx).same(&shell) {
            self.shell.cursor = 0;
            cx.emit(SettingsEvent::ShellChanged(shell));
        }
        cx.notify();
    }

    fn set_shell_menu_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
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

    fn reset_appearance(&mut self, cx: &mut Context<Self>) {
        let default = theme::Appearance::default();
        self.appearance.cursor = theme::Appearance::ALL
            .iter()
            .position(|a| *a == default)
            .unwrap_or(0);
        self.appearance.scroll_to_cursor();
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

    fn toggle_recording(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(&shortcut) = Shortcut::ALL.get(index) else {
            return;
        };
        self.shortcut.cursor = index;
        if self.recording == Some(shortcut) {
            self.stop_recording();
            cx.notify();
        } else {
            self.start_recording(shortcut, cx);
        }
    }

    fn reset_shortcut(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(&shortcut) = Shortcut::ALL.get(index) else {
            return;
        };
        self.shortcut.cursor = index;
        self.stop_recording();
        if Keymap::global(cx).is_customized(shortcut) {
            cx.emit(SettingsEvent::ShortcutReset(shortcut));
        }
        cx.notify();
    }

    fn on_picker_key(&mut self, event: &KeyDownEvent, appearance: bool, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let (nav, cursor) = if appearance {
            (
                self.appearance.nav(key, theme::Appearance::ALL.len()),
                self.appearance.cursor,
            )
        } else {
            (
                self.family.nav(key, self.families.len()),
                self.family.cursor,
            )
        };
        if !nav {
            match key {
                "enter" | "space" if appearance => self.choose_appearance(cursor, cx),
                "enter" | "space" => self.choose_family(cursor, cx),
                _ => return,
            }
        }
        if appearance {
            self.appearance.scroll_to_cursor();
        } else {
            self.family.scroll_to_cursor();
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
        let key = event.keystroke.key.as_str();
        if self.shortcut.nav(key, Shortcut::ALL.len()) {
            self.shortcut
                .scroll
                .scroll_to_item(shortcut_child_index(self.shortcut.cursor));
        } else {
            match key {
                "enter" => self.toggle_recording(self.shortcut.cursor, cx),
                "delete" | "backspace" => self.reset_shortcut(self.shortcut.cursor, cx),
                _ => return,
            }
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
            "escape" if self.shell_menu_open => self.set_shell_menu_open(false, window, cx),
            "escape" if !self.project_root_picker_pending => cx.emit(SettingsEvent::Closed),
            "f6" if event.keystroke.modifiers.shift => self.step_dialog_focus(false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_close = !self.project_root_picker_pending;
        div()
            .h(px(chrome::TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .pl(px(chrome::TOOLBAR_INSET))
            .pr(px(chrome::COMPACT_GAP))
            .border_b_1()
            .border_color(theme::edge())
            .child(
                div()
                    .font_family(chrome::HEADING_FONT)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(chrome::DIALOG_HEADING_SIZE))
                    .text_color(theme::bone())
                    .child("Settings"),
            )
            .child(
                icon_button(
                    "settings-close",
                    "icons/close.svg",
                    chrome::ICON_SIZE,
                    chrome::CONTROL_HEIGHT,
                    can_close,
                )
                .track_focus(&self.first_stop.clone().tab_stop(can_close))
                .tooltip(text_tooltip("Close settings · Esc"))
                .on_click_if(
                    can_close,
                    cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed)),
                ),
            )
    }

    fn tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        const TABS: [(&str, &str, SettingsTab); 5] = [
            ("settings-tab-terminal", "Terminal", SettingsTab::Terminal),
            ("settings-tab-agentic", "Agentic", SettingsTab::Agentic),
            ("settings-tab-projects", "Projects", SettingsTab::Projects),
            (
                "settings-tab-appearance",
                "Appearance",
                SettingsTab::Appearance,
            ),
            ("settings-tab-keyboard", "Keyboard", SettingsTab::Keyboard),
        ];
        div()
            .h(px(chrome::CONTROL_HEIGHT + chrome::SMALL_GAP))
            .flex_shrink_0()
            .flex()
            .px(px(chrome::INSET))
            .border_b_1()
            .border_color(theme::edge())
            .children(TABS.map(|(id, label, which)| {
                let active = self.tab == which;
                div()
                    .id(id)
                    .group(id)
                    .h_full()
                    .px(px(chrome::CONTROL_INSET))
                    .pt(px(2.0))
                    .flex()
                    .items_center()
                    .border_b_2()
                    .border_color(if active {
                        theme::focus()
                    } else {
                        gpui::rgba(0)
                    })
                    .text_color(if active { theme::bone() } else { theme::ash() })
                    .tab_index(0)
                    .cursor_pointer()
                    .when(!active, |t| t.hover(|s| s.bg(theme::panel_hover())))
                    .focus_visible(|s| s.bg(theme::selection()))
                    .on_click(cx.listener(move |v, _, _, cx| v.select_tab(which, cx)))
                    .child(hover_label(id, label))
            }))
    }

    fn stepper(&self, spec: StepSpec, value: String, cx: &Context<Self>) -> Div {
        let btn = |id, glyph, tip, ok, dir| {
            // Always focusable so reaching a limit never strands keyboard focus.
            div()
                .id(id)
                .size(px(chrome::STEPPER_BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .border_1()
                .border_color(gpui::rgba(0))
                .text_size(px(16.0))
                .text_color(if ok { theme::bone() } else { theme::smoke() })
                .tab_index(0)
                .tooltip(text_tooltip(tip))
                .when(!ok, |b| b.opacity(0.42))
                .when(ok, |b| {
                    b.cursor_pointer()
                        .hover(|s| s.bg(theme::panel_hover()))
                        .active(|s| s.bg(theme::selection()))
                })
                .focus_visible(|s| s.border_color(theme::focus()).bg(theme::panel_lift()))
                .on_click_if(
                    ok,
                    cx.listener(move |v, _, _, cx| v.step_font(spec.step, dir, cx)),
                )
                .child(glyph)
        };
        let (down, up) = (
            btn(spec.down.0, "−", spec.down.1, spec.down.2, -1),
            btn(spec.up.0, "+", spec.up.1, spec.up.2, 1),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(chrome::SMALL_GAP))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(chrome::COMPACT_GAP))
                    .child(section_label(spec.title))
                    .child(detail_text(spec.range)),
            )
            .child(
                div()
                    .h(px(chrome::STEPPER_BUTTON))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .rounded(px(chrome::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme::edge())
                    .child(down)
                    .child(
                        div()
                            .min_w(px(76.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_l_1()
                            .border_r_1()
                            .border_color(theme::edge())
                            .font_family(theme::mono())
                            .text_color(theme::bone())
                            .child(value),
                    )
                    .child(up),
            )
    }

    fn capability_buttons(&self, cx: &mut Context<Self>) -> Div {
        use crate::services::capabilities::Provider;
        let providers = [(Provider::Codex, "Codex"), (Provider::Agy, "AGY")];
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(chrome::SMALL_GAP))
            .child(div().flex_1().child(section_label("Capabilities")))
            .children(
                providers
                    .into_iter()
                    .enumerate()
                    .map(|(i, (provider, name))| {
                        button(
                            ("settings-caps", i),
                            name,
                            ButtonVariant::Secondary,
                            26.,
                            8.,
                            self.project.is_some(),
                        )
                        .on_click(
                            cx.listener(move |v, _, w, cx| v.show_capabilities(provider, w, cx)),
                        )
                    }),
            )
    }

    fn show_capabilities(
        &mut self,
        provider: crate::services::capabilities::Provider,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    fn font_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (family, size, lh, lh_px, shrink, grow, tighten, loosen) = {
            let f = Self::font(self.tab, cx);
            (
                f.family.clone(),
                f.size,
                f.line_height,
                f.line_height_px(),
                f.stepped_size(-1).is_some(),
                f.stepped_size(1).is_some(),
                f.stepped_line_height(-1).is_some(),
                f.stepped_line_height(1).is_some(),
            )
        };
        let prompt = TerminalShell::global(cx).prompt_preview();
        let list_focused = self.family.focus.is_focused(window);
        div()
            .id("settings-terminal")
            .flex_1()
            .min_h_0()
            .px(px(chrome::CONTENT_INSET))
            .py(px(chrome::INSET))
            .flex()
            .gap(px(chrome::CONTENT_INSET))
            .child(selector_list(
                "Font family",
                "settings-families",
                &self.family,
                cx.listener(|v, e: &KeyDownEvent, _, cx| v.on_picker_key(e, false, cx)),
                self.families.iter().enumerate().map(|(index, name)| {
                    selector_row(
                        ("settings-family", index),
                        self.family.cursor == index,
                        list_focused,
                        *name == family,
                        cx.listener(move |v, _, w, cx| {
                            w.focus(&v.family.focus);
                            v.choose_family(index, cx);
                        }),
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(name.clone())
                            .text_size(px(14.0))
                            .child(name.clone()),
                    )
                }),
                self.family_hint.clone(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(chrome::GAP))
                    .child(
                        div()
                            .flex()
                            .gap(px(chrome::CONTENT_INSET))
                            .child(self.stepper(
                                StepSpec {
                                    title: "Size",
                                    range: "9–24 px",
                                    down: ("size-down", "Smaller text", shrink),
                                    up: ("size-up", "Larger text", grow),
                                    step: TerminalFont::stepped_size,
                                },
                                format!("{size} px"),
                                cx,
                            ))
                            .child(self.stepper(
                                StepSpec {
                                    title: "Line height",
                                    range: "1.0–1.8×",
                                    down: ("line-height-down", "Tighter rows", tighten),
                                    up: ("line-height-up", "Looser rows", loosen),
                                    step: TerminalFont::stepped_line_height,
                                },
                                format!("{lh:.1}×"),
                                cx,
                            )),
                    )
                    .when(self.tab == SettingsTab::Terminal, |el| el.child(self.shell_picker(cx)))
                    .when(self.tab == SettingsTab::Agentic, |el| {
                        el.child(self.capability_buttons(cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .gap(px(chrome::SMALL_GAP))
                            .child(section_label("Preview"))
                            .child(if self.tab == SettingsTab::Agentic {
                                div().flex_1().min_h_0().overflow_hidden().p(px(chrome::INSET))
                                    .rounded(px(chrome::CONTROL_RADIUS)).bg(theme::canvas())
                                    .font_family(family).text_size(px(size)).line_height(px(lh_px))
                                    .text_color(theme::bone()).child("What changed?\n\nI updated the layout and checked that long messages wrap correctly.").into_any_element()
                            } else {
                                preview(family, size, lh_px, prompt).into_any_element()
                            }),
                    ),
            )
    }

    fn shell_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.shell_menu_open;
        let current = self.active_shell(TerminalShell::global(cx));
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(chrome::SMALL_GAP))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(chrome::COMPACT_GAP))
                    .child(section_label("Default shell"))
                    .child(detail_text("Used for new terminals")),
            )
            .child(
                div()
                    .relative()
                    .on_children_prepainted(cx.processor(|v, b: Vec<Bounds<Pixels>>, _, _| {
                        v.shell_bounds = b.first().copied()
                    }))
                    .child(
                        div()
                            .id("settings-shell-trigger")
                            .debug_selector(|| "settings-shell-trigger".into())
                            .track_focus(&self.shell_trigger_focus)
                            .h(px(chrome::CONTROL_HEIGHT))
                            .w_full()
                            .px(px(chrome::COMPACT_GAP))
                            .flex()
                            .items_center()
                            .gap(px(chrome::COMPACT_GAP))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(if open { theme::focus() } else { theme::edge() })
                            .bg(if open {
                                theme::selection()
                            } else {
                                theme::canvas()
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
                                if e.keystroke.key == "down" {
                                    cx.stop_propagation();
                                    v.set_shell_menu_open(true, w, cx);
                                }
                            }))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.set_shell_menu_open(!v.shell_menu_open, w, cx)
                            }))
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
                    ),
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
            .rounded(px(chrome::CONTROL_RADIUS))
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
        let mut rows = Vec::with_capacity(Shortcut::ALL.len() + 3);
        let mut prev_group = None;
        for (index, shortcut) in Shortcut::ALL.into_iter().enumerate() {
            if prev_group != Some(shortcut.group()) {
                prev_group = Some(shortcut.group());
                rows.push(
                    div()
                        .id(("settings-group", index))
                        .h(px(chrome::SHORTCUT_ROW_HEIGHT))
                        .px(px(chrome::COMPACT_GAP))
                        .pt(px(chrome::COMPACT_GAP))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(theme::edge())
                        .font_family(chrome::HEADING_FONT)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(18.0))
                        .text_color(theme::bone())
                        .child(shortcut.group().label())
                        .into_any_element(),
                );
            }
            rows.push(
                self.shortcut_row(index, shortcut, list_focused, cx)
                    .into_any_element(),
            );
        }
        div()
            .id("settings-keyboard")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .px(px(chrome::INSET))
            .pt(px(chrome::COMPACT_GAP))
            .child(
                div()
                    .h(px(chrome::DETAIL_LINE_HEIGHT + chrome::SMALL_GAP))
                    .px(px(chrome::COMPACT_GAP))
                    .pr(px(chrome::SCROLLBAR_GUTTER + chrome::COMPACT_GAP))
                    .flex()
                    .items_center()
                    .gap(px(chrome::GAP))
                    .child(div().flex_1().child(section_label("Action")))
                    .child(
                        div()
                            .w(px(CHIP_COLUMN_WIDTH))
                            .flex_shrink_0()
                            .child(section_label("Shortcut")),
                    )
                    .child(
                        div()
                            .w(px(ROW_BUTTON_WIDTH * 2.0 + chrome::GAP))
                            .flex_shrink_0(),
                    ),
            )
            .child(scrollable_box(
                "settings-shortcuts",
                &self.shortcut,
                gpui::rgba(0),
                cx.listener(|v, e: &KeyDownEvent, _, cx| v.on_shortcut_key(e, cx)),
                rows,
            ))
    }

    fn shortcut_row(
        &self,
        index: usize,
        shortcut: Shortcut,
        list_focused: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let recording = self.recording == Some(shortcut);
        let selected = self.shortcut.cursor == index;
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
                    DEFAULT_CHIPS[index]
                        .iter()
                        .cloned()
                        .map(|c| key_chip(c, false)),
                ),
            }
            .into_any_element()
        };
        div()
            .id(("settings-shortcut", index))
            .relative()
            .min_h(px(chrome::SHORTCUT_ROW_HEIGHT))
            .pl(px(chrome::COMPACT_GAP))
            .pr(px(chrome::SCROLLBAR_GUTTER + chrome::COMPACT_GAP))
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
                v.shortcut.cursor = index;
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
                            ("shortcut-change", index),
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
                            v.toggle_recording(index, cx);
                        })),
                    )
                    .child(div().w(px(ROW_BUTTON_WIDTH)).flex_shrink_0().when(
                        customized,
                        |slot| {
                            slot.child(
                                row_button(("shortcut-reset", index), "Reset")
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
                                        v.reset_shortcut(index, cx);
                                    })),
                            )
                        },
                    )),
            )
            .when_some(
                self.rejection.as_ref().filter(|_| recording).cloned(),
                |row, msg| {
                    row.child(
                        div()
                            .mt(px(chrome::SMALL_GAP / 2.0))
                            .px(px(chrome::COMPACT_GAP))
                            .py(px(chrome::SMALL_GAP / 2.0))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .bg(theme::error_wash())
                            .text_size(px(chrome::DETAIL_TEXT_SIZE))
                            .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                            .text_color(theme::error())
                            .child(msg),
                    )
                },
            )
    }

    fn appearance_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_focused = self.appearance.focus.is_focused(window);
        let active = theme::appearance();
        div()
            .id("settings-appearance")
            .flex_1()
            .min_h_0()
            .px(px(chrome::CONTENT_INSET))
            .py(px(chrome::INSET))
            .flex()
            .gap(px(chrome::CONTENT_INSET))
            .child(selector_list(
                "Theme",
                "settings-themes",
                &self.appearance,
                cx.listener(|v, e: &KeyDownEvent, _, cx| v.on_picker_key(e, true, cx)),
                theme::Appearance::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, appearance)| {
                        selector_row(
                            ("settings-theme", index),
                            self.appearance.cursor == index,
                            list_focused,
                            appearance == active,
                            cx.listener(move |v, _, w, cx| {
                                w.focus(&v.appearance.focus);
                                v.choose_appearance(index, cx);
                            }),
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(chrome::COMPACT_GAP))
                                .child(
                                    div()
                                        .size(px(12.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(appearance.swatch())
                                        .border_1()
                                        .border_color(appearance.swatch_accent()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(appearance.label()),
                                ),
                        )
                        .debug_selector(move || format!("settings-theme-{index}"))
                    }),
                "11 themes · ↑ ↓ then Enter to choose",
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(chrome::SMALL_GAP))
                    .child(section_label("Preview"))
                    .child(appearance_preview(active)),
            )
    }

    fn projects_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
        div()
            .id("settings-projects")
            .flex_1()
            .min_h_0()
            .px(px(chrome::CONTENT_INSET))
            .py(px(chrome::INSET))
            .flex()
            .flex_col()
            .gap(px(chrome::GAP + chrome::SMALL_GAP))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(chrome::SMALL_GAP))
                    .child(section_label("Default projects folder"))
                    .child(detail_text(
                        "Root directory where Create project makes new empty project folders.",
                    ))
                    .child(
                        div()
                            .mt(px(2.0))
                            .p(px(chrome::INSET))
                            .flex()
                            .flex_col()
                            .gap(px(chrome::INSET))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(if error_message.is_some() {
                                theme::error()
                            } else {
                                theme::edge()
                            })
                            .bg(theme::canvas())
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
                                    .gap(px(chrome::COMPACT_GAP))
                                    .child(
                                        action_button(
                                            "settings-project-root-choose",
                                            choose_label,
                                            !pending,
                                        )
                                        .debug_selector(|| "settings-project-root-choose".into())
                                        .track_focus(
                                            &self.project_root_choose_focus.clone().tab_stop(!pending),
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
                                            .on_click_if(
                                                !pending,
                                                move |_, _, cx| cx.reveal_path(&dir),
                                            ),
                                        )
                                    }),
                            ),
                    )
                    .when_some(error_message, |col, msg| {
                        col.child(
                            div()
                                .px(px(chrome::COMPACT_GAP))
                                .py(px(chrome::SMALL_GAP))
                                .rounded(px(chrome::CONTROL_RADIUS))
                                .bg(theme::error_wash())
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                                .text_color(theme::error())
                                .child(msg),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(chrome::SMALL_GAP))
                    .child(section_label("New project location"))
                    .child(match example_prefix {
                        Some(prefix) => div()
                            .p(px(chrome::INSET))
                            .flex()
                            .flex_col()
                            .gap(px(chrome::SMALL_GAP))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(theme::edge())
                            .bg(theme::canvas())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .min_w_0()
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
                            )
                            .child(detail_text(
                                "Create project makes an empty folder with the name you enter and opens it in Zeod.",
                            )),
                        None => div()
                            .p(px(chrome::INSET))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .border_1()
                            .border_color(theme::edge())
                            .bg(theme::canvas())
                            .child(detail_text(
                                "Choose a root folder above to enable Create project. You can still open any existing folder with Add project.",
                            )),
                    }),
            )
    }

    fn footer(&self, resettable: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let can_close = !self.project_root_picker_pending;
        let (reset_label, hint_text) = match self.tab {
            SettingsTab::Terminal => (
                "Reset terminal",
                "Font applies immediately · Shell applies to new terminals.",
            ),
            SettingsTab::Agentic => (
                "Reset font",
                "Applies to Codex and Antigravity chats immediately.",
            ),
            SettingsTab::Projects => ("Clear folder", "Used when creating a new project."),
            SettingsTab::Appearance => (
                "Reset theme",
                "Changes apply to files, diffs, and terminals immediately.",
            ),
            SettingsTab::Keyboard => (
                "Reset all shortcuts",
                "↑ ↓ select · Enter change · Delete reset",
            ),
        };
        let tab = self.tab;
        div()
            .h(px(chrome::TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(chrome::GAP))
            .px(px(chrome::TOOLBAR_INSET))
            .border_t_1()
            .border_color(theme::edge())
            .child(
                action_button("settings-reset", reset_label, resettable).on_click_if(
                    resettable,
                    cx.listener(move |v, _, w, cx| match tab {
                        SettingsTab::Terminal | SettingsTab::Agentic => {
                            v.reset_font_tab(cx);
                            w.focus(&v.family.focus);
                        }
                        SettingsTab::Projects => {
                            v.clear_project_root(cx);
                            w.focus(&v.project_root_choose_focus);
                        }
                        SettingsTab::Appearance => {
                            v.reset_appearance(cx);
                            w.focus(&v.appearance.focus);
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
                    chrome::CONTROL_INSET,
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
            chrome::DIALOG_WIDTH.min((f32::from(vp.width) - chrome::DIALOG_MARGIN).max(320.0));
        let height = chrome::DIALOG_HEIGHT
            .min((f32::from(vp.height) - chrome::DIALOG_MARGIN * 2.0).max(320.0));
        let (body, resettable, open_shell_menu) = match self.tab {
            SettingsTab::Terminal => (
                self.font_tab(window, cx).into_any_element(),
                !TerminalFont::global(cx).is_default() || !TerminalShell::global(cx).is_default(),
                self.shell_menu_open,
            ),
            SettingsTab::Agentic => (
                self.font_tab(window, cx).into_any_element(),
                AgentFont::global(cx) != AgentFont::defaults(),
                false,
            ),
            SettingsTab::Projects => (
                self.projects_tab(cx).into_any_element(),
                !ProjectRoot::global(cx).is_default() && !self.project_root_picker_pending,
                false,
            ),
            SettingsTab::Appearance => (
                self.appearance_tab(window, cx).into_any_element(),
                theme::appearance() != theme::Appearance::default(),
                false,
            ),
            SettingsTab::Keyboard => (
                self.keyboard_tab(window, cx).into_any_element(),
                Keymap::global(cx).has_customizations(),
                false,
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
                    .bg(theme::floor())
                    .border_1()
                    .border_color(theme::edge_hard())
                    .rounded(px(chrome::CONTROL_RADIUS))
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
                    .child(self.tab_strip(cx))
                    .child(body)
                    .child(self.footer(resettable, cx)),
            )
            // Sibling rather than nested `deferred(...)`: SettingsPanel renders inside TerminalManager's
            // deferred layer, and GPUI 0.2.2 panics on nested `defer_draw`.
            .when_some(self.capabilities.as_ref(), |el, (sheet, _)| {
                el.child(sheet.clone())
            })
            .when(open_shell_menu, |scrim| {
                let menu_width = self
                    .shell_bounds
                    .map_or(280.0, |b| f32::from(b.size.width))
                    .max(220.0);
                let mut popup = anchored().snap_to_window_with_margin(px(chrome::GAP));
                if let Some(b) = self.shell_bounds {
                    popup = popup.position(point(b.left(), b.bottom() + px(chrome::MENU_GAP)));
                }
                scrim.child(popup.child(self.shell_menu(menu_width, window, cx)))
            })
    }
}

/// Position of a shortcut among its list's direct children, counting group headings.
fn shortcut_child_index(index: usize) -> usize {
    index + 1 + Shortcut::ALL[index].group() as usize
}

fn section_label(text: &'static str) -> Div {
    detail_text(text).font_weight(FontWeight::SEMIBOLD)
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

fn selector_list<I: IntoIterator<Item = E>, E: IntoElement>(
    heading: &'static str,
    id: &'static str,
    list: &ListState,
    on_key: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    rows: I,
    footer_hint: impl Into<SharedString>,
) -> Div {
    div()
        .w(px(chrome::FONT_LIST_WIDTH))
        .flex_shrink_0()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(chrome::SMALL_GAP))
        .child(section_label(heading))
        .child(
            scrollable_box(id, list, theme::edge(), on_key, rows)
                .min_h(px(chrome::FONT_ROW_HEIGHT * 4.0)),
        )
        .child(detail_text(footer_hint))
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
        .child("Press the new shortcut")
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

/// Sample output in the chosen font, with ambiguous glyphs that expose a poor fit.
fn preview(
    family: SharedString,
    size: f32,
    line_height_px: f32,
    prompt: &'static str,
) -> impl IntoElement {
    div()
        .id("settings-preview")
        .flex_1()
        .min_h(px(96.0))
        .p(px(chrome::INSET))
        .overflow_hidden()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(theme::edge())
        .bg(theme::canvas())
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
                .child("test result: ok. 128 passed; 0 failed"),
        )
        .child("0O 1lI |!  {} [] () -> => != ==")
        .child("The quick brown fox jumps over the lazy dog")
}

/// Live miniature of the workbench chrome, explorer, and diff tones in the active theme.
fn appearance_preview(active: theme::Appearance) -> impl IntoElement {
    let files = [
        ("main.rs", theme::bone(), true),
        ("theme.rs", theme::git_modified(), false),
        ("grid.rs", theme::git_added(), false),
        ("target", theme::git_ignored(), false),
    ];
    let diff = [
        ("// quiet chrome, live diff", theme::ash(), None),
        (
            "− let height = 134.0;",
            theme::bone(),
            Some(theme::diff_removed()),
        ),
        (
            "+ let height = 82.0;",
            theme::bone(),
            Some(theme::diff_added()),
        ),
    ];
    let prompt = [
        ("$", theme::focus()),
        ("cargo test", theme::bone()),
        ("ok", theme::success()),
    ];
    div()
        .id("settings-appearance-preview")
        .flex_1()
        .min_h(px(140.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(theme::edge())
        .bg(theme::canvas())
        .child(
            div()
                .h(px(30.0))
                .px(px(10.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(10.0))
                .bg(theme::chrome())
                .border_b_1()
                .border_color(theme::edge())
                .child(
                    div()
                        .font_family(chrome::HEADING_FONT)
                        .text_size(px(16.0))
                        .text_color(theme::focus())
                        .child("Zeod."),
                )
                .child(
                    div()
                        .h_full()
                        .px(px(6.0))
                        .flex()
                        .items_center()
                        .border_b_2()
                        .border_color(theme::focus())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::bone())
                        .child("workspace"),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme::ash())
                        .child("api"),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .font_family(theme::mono())
                        .text_size(px(10.0))
                        .text_color(theme::ash())
                        .child(active.label()),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .w(px(116.0))
                        .flex_shrink_0()
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .bg(theme::floor())
                        .border_r_1()
                        .border_color(theme::edge())
                        .text_size(px(11.0))
                        .line_height(px(16.0))
                        .children(files.map(|(name, color, selected)| {
                            div()
                                .px(px(6.0))
                                .text_color(color)
                                .when(selected, |r| {
                                    r.py(px(2.0)).rounded(px(3.0)).bg(theme::selection())
                                })
                                .child(name)
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .p(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .font_family(theme::mono())
                        .text_size(px(11.0))
                        .line_height(px(18.0))
                        .children(diff.map(|(line, fg, bg)| {
                            div()
                                .px(px(6.0))
                                .text_color(fg)
                                .when_some(bg, |r, bg| r.rounded(px(2.0)).bg(bg))
                                .child(line)
                        }))
                        .child(
                            div()
                                .mt(px(4.0))
                                .px(px(6.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .children(prompt.map(|(t, c)| div().text_color(c).child(t))),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Entity, TestAppContext, deferred};

    use super::*;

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
            let panel = cx.new(|cx| SettingsPanel::new(tab, cx));
            cx.subscribe(&panel, move |_, _, ev, _| {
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
    async fn settings_tab_and_shift_tab_reach_lists_and_buttons_and_wrap(cx: &mut TestAppContext) {
        let (panel, _events, vcx) = open_settings(SettingsTab::Keyboard, cx);
        vcx.run_until_parked();

        // Tab through the Keyboard tab and verify shortcut list, Close, and Done are reachable.
        let mut saw_close = false;
        let mut saw_shortcuts = false;
        let mut saw_done = false;
        for _ in 0..16 {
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

        // Shift+Tab from first_stop wraps back to last_stop inside the dialog.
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
        let (panel, events, vcx) = open_settings(SettingsTab::Keyboard, cx);
        vcx.run_until_parked();

        vcx.update_entity(&panel, |p, cx| {
            p.start_recording(Shortcut::AddProject, cx);
            assert_eq!(p.recording, Some(Shortcut::AddProject));
            // Resetting another shortcut stops recording on the previous row.
            p.reset_shortcut(1, cx);
            assert!(p.recording.is_none());
            assert!(p._recorder.is_none());
        });

        // Switch to Terminal tab, render it, focus shell trigger, then send Enter key-down + key-up.
        vcx.update_entity(&panel, |p, cx| {
            p.select_tab(SettingsTab::Terminal, cx);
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
        // Escape closes shell menu without closing Settings.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&panel, |p, _| {
            assert!(!p.shell_menu_open);
        });
        assert!(events.borrow().is_empty());
    }
}
