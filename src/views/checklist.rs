//! Headerless project outline. The manager owns saving; this view owns editing and undo.

use std::collections::VecDeque;

use gpui::{
    AnyElement, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollHandle, SharedString,
    Stateful, Subscription, Window, anchored, deferred, div, prelude::*, px,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    menu::PopupMenu,
};

use super::controls::{
    ButtonVariant, FocusVisible, button, deferred_menu_item, detail_text, focus_bar, hover_label,
    icon_button, icon_svg, step_list, text_tooltip,
};
use crate::services::checklist::{Checklist, MAX_DEPTH, Section};
use crate::theme::{self, terminal_manager as chrome};

gpui::actions!(checklist, [IndentReminder, OutdentReminder]);

/// Left padding shared by every row so labels, editors, and add controls align.
const ROW_INSET: f32 = 10.0;
const UNDO_LIMIT: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection(usize, Option<usize>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Add(usize, Option<usize>),
    Task(usize, usize),
    Section(usize),
    NewSection,
}

#[derive(Clone, Copy)]
enum Command {
    Rename,
    Add,
    Child,
    Indent,
    Outdent,
    Delete,
}

pub(super) struct ChecklistChanged;

pub(super) struct ChecklistView {
    data: Checklist,
    visible_rows: Vec<Selection>,
    progress: Vec<Vec<(usize, usize)>>,
    no_reminders: bool,
    focus: FocusHandle,
    editor_focus: FocusHandle,
    input: Entity<InputState>,
    _input_subscription: Subscription,
    _focus_subscriptions: [Subscription; 2],
    editing: Option<Edit>,
    selected: Option<Selection>,
    row_menu: Option<(Selection, Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    dismissed_menu_sel: Option<Selection>,
    undo: VecDeque<Checklist>,
    /// Banner copy for the delete that `Undo` can still reverse.
    deleted: Option<&'static str>,
    scroll: ScrollHandle,
}

impl EventEmitter<ChecklistChanged> for ChecklistView {}

impl ChecklistView {
    pub(super) fn bind_keys(cx: &mut gpui::App) {
        cx.bind_keys([
            gpui::KeyBinding::new("tab", IndentReminder, Some("Checklist")),
            gpui::KeyBinding::new("ctrl-[", OutdentReminder, Some("Checklist")),
        ]);
    }

    pub(super) fn new(data: Checklist, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let editor_focus = cx.focus_handle();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Add a reminder…"));
        let sub = cx.subscribe_in(&input, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.submit(window, cx);
            }
        });
        let panel_blur = cx.on_focus_out(&focus, window, |v, _, _, cx| {
            let changed = v.selected.take().is_some()
                | v.editing.take().is_some()
                | v.row_menu.take().is_some();
            if changed {
                cx.notify();
            }
        });
        let editor_blur = cx.on_focus_out(&editor_focus, window, |v, _, _, cx| {
            if v.editing.take().is_some() {
                cx.notify();
            }
        });
        let mut view = Self {
            data,
            visible_rows: Vec::new(),
            progress: Vec::new(),
            no_reminders: true,
            focus,
            editor_focus,
            input,
            _input_subscription: sub,
            _focus_subscriptions: [panel_blur, editor_blur],
            editing: None,
            selected: None,
            row_menu: None,
            dismissed_menu_sel: None,
            undo: VecDeque::new(),
            deleted: None,
            scroll: ScrollHandle::new(),
        };
        view.recompute_cache();
        view
    }

    pub(super) fn snapshot(&self) -> Checklist {
        self.data.clone()
    }
    pub(super) fn open_count(&self) -> usize {
        self.data.open_count()
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.focus);
        }
    }

    fn recompute_cache(&mut self) {
        self.visible_rows.clear();
        self.progress.clear();
        self.no_reminders = true;
        for (s, section) in self.data.sections.iter().enumerate() {
            self.no_reminders &= section.tasks.is_empty();
            self.visible_rows.push(Selection(s, None));
            self.visible_rows
                .extend(section.visible().into_iter().map(|t| Selection(s, Some(t))));
            self.progress.push(section.progress_all());
        }
        if let Some(sel) = self.selected
            && !self.visible_rows.contains(&sel)
        {
            let fallback = Selection(sel.0, None);
            self.selected = self.visible_rows.contains(&fallback).then_some(fallback);
        }
        if self
            .row_menu
            .as_ref()
            .is_some_and(|(sel, ..)| !self.visible_rows.contains(sel))
        {
            self.row_menu = None;
        }
    }

    fn scroll_to_editor(&self) {
        let index = self.visible_rows.len() + usize::from(self.no_reminders);
        self.scroll.scroll_to_bottom();
        self.scroll.scroll_to_item(index);
    }

    fn checkpoint(&mut self) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(self.data.clone());
        self.deleted = None;
    }

    fn is_valid_selection(&self, Selection(s, t): Selection) -> bool {
        self.data
            .sections
            .get(s)
            .is_some_and(|sec| t.is_none_or(|i| i < sec.tasks.len()))
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.recompute_cache();
        cx.emit(ChecklistChanged);
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.editing.take().is_none() {
            return false;
        }
        window.focus(&self.focus);
        cx.notify();
        true
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = self.undo.pop_back() else {
            return;
        };
        self.data = data;
        self.selected = None;
        self.editing = None;
        self.row_menu = None;
        self.deleted = None;
        window.focus(&self.focus);
        self.changed(cx);
    }

    fn begin(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        let value = match edit {
            Edit::Task(s, t) => {
                let Some(task) = self.data.sections.get(s).and_then(|sec| sec.tasks.get(t)) else {
                    return;
                };
                task.label.clone()
            }
            Edit::Section(s) => {
                let Some(sec) = self.data.sections.get(s) else {
                    return;
                };
                sec.label.clone()
            }
            Edit::Add(..) | Edit::NewSection => String::new(),
        };
        self.row_menu = None;
        self.editing = Some(edit);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(edit_meta(edit).1, window, cx);
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        self.scroll_to_editor();
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.editing else { return };
        let value = self.input.read(cx).value().trim().to_owned();
        if value.is_empty() {
            self.input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        self.checkpoint();
        match edit {
            Edit::Add(s, parent) => {
                if self.data.sections.is_empty() {
                    self.data.sections.push(Section::new("Workspace".into()));
                }
                let index = self.data.sections[s].add(value, parent);
                self.selected = Some(Selection(s, Some(index)));
            }
            Edit::Task(s, t) => self.data.sections[s].tasks[t].label = value,
            Edit::Section(s) => self.data.sections[s].label = value,
            Edit::NewSection => {
                self.data.sections.push(Section::new(value));
                let s = self.data.sections.len() - 1;
                self.selected = Some(Selection(s, None));
                self.editing = Some(Edit::Add(s, None));
            }
        }
        let close = matches!(edit, Edit::Task(..) | Edit::Section(_));
        if close {
            self.editing = None;
        }
        let next = self.editing;
        self.input.update(cx, |input, cx| {
            if let Some(next) = next {
                input.set_placeholder(edit_meta(next).1, window, cx);
            }
            input.set_value("", window, cx);
            if !close {
                input.focus(window, cx);
            }
        });
        if close {
            window.focus(&self.focus);
        }
        self.changed(cx);
        if !close {
            self.scroll_to_editor();
        }
    }

    fn collapse(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if !self.is_valid_selection(selection) {
            return;
        }
        let prev_selected = self.selected;
        let section = &mut self.data.sections[selection.0];
        match selection.1 {
            Some(t) if section.subtree_end(t) > t + 1 => section.tasks[t].collapsed ^= true,
            Some(_) => return,
            None => section.collapsed ^= true,
        }
        self.recompute_cache();
        if prev_selected.is_some_and(|cur| !self.visible_rows.contains(&cur)) {
            self.selected = self.visible_rows.contains(&selection).then_some(selection);
        }
        cx.emit(ChecklistChanged);
        cx.notify();
    }

    fn toggle(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if !self.is_valid_selection(selection) {
            return;
        }
        if let Selection(s, Some(t)) = selection {
            self.checkpoint();
            self.data.sections[s].toggle(t);
            self.changed(cx);
        } else {
            self.collapse(selection, cx);
        }
    }

    fn command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.data.sections.is_empty() {
            if matches!(command, Command::Add | Command::Child) {
                self.begin(Edit::Add(0, None), window, cx);
            }
            return;
        }
        let selection = match command {
            Command::Add | Command::Child => self.selected.unwrap_or(Selection(0, None)),
            _ => match self.selected {
                Some(sel) => sel,
                None => return,
            },
        };
        if !self.is_valid_selection(selection) {
            self.selected = None;
            return;
        }
        let Selection(s, task) = selection;
        match command {
            Command::Rename => self.begin(
                task.map_or(Edit::Section(s), |t| Edit::Task(s, t)),
                window,
                cx,
            ),
            Command::Add => self.begin(Edit::Add(s, None), window, cx),
            Command::Child => {
                if task.is_none_or(|t| self.data.sections[s].tasks[t].depth < MAX_DEPTH) {
                    self.begin(Edit::Add(s, task), window, cx);
                }
            }
            Command::Indent | Command::Outdent => {
                let outdent = matches!(command, Command::Outdent);
                if let Some(t) = task
                    && self.data.sections[s].can_indent(t, outdent)
                {
                    self.checkpoint();
                    if let Some(next) = self.data.sections[s].indent(t, outdent) {
                        self.selected = Some(Selection(s, Some(next)));
                        self.changed(cx);
                    }
                }
            }
            Command::Delete => {
                self.checkpoint();
                if let Some(t) = task {
                    self.data.sections[s].remove(t);
                } else {
                    self.data.sections.remove(s);
                }
                self.selected = None;
                self.editing = None;
                self.deleted = Some(if task.is_some() {
                    "Reminder deleted"
                } else {
                    "Section deleted"
                });
                self.changed(cx);
            }
        }
    }

    fn handle_indent(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus.is_focused(window)
            && self.editing.is_none()
            && matches!(self.selected, Some(Selection(_, Some(_))))
        {
            self.command(command, window, cx);
        } else {
            cx.propagate();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key == "escape" {
            if self.cancel_edit(window, cx) {
                cx.stop_propagation();
                return;
            }
            if self.focus.is_focused(window) && self.selected.take().is_some() {
                self.row_menu = None;
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if !self.focus.is_focused(window) {
            return;
        }
        match key.key.as_str() {
            "up" | "down" | "home" | "end" => {
                let cur = self
                    .selected
                    .and_then(|s| self.visible_rows.iter().position(|r| *r == s));
                let Some(next) = step_list(cur, self.visible_rows.len(), key.key.as_str()) else {
                    return;
                };
                self.row_menu = None;
                self.selected = Some(self.visible_rows[next]);
                self.scroll.scroll_to_item(next);
                cx.notify();
            }
            "space" => {
                if let Some(s) = self.selected {
                    self.toggle(s, cx);
                }
            }
            "left" | "right" => {
                if let Some(sel) = self.selected
                    && self.is_valid_selection(sel)
                {
                    let collapsed = sel.1.map_or(self.data.sections[sel.0].collapsed, |t| {
                        self.data.sections[sel.0].tasks[t].collapsed
                    });
                    if collapsed == (key.key == "right") {
                        self.collapse(sel, cx);
                    }
                }
            }
            "enter" => self.command(
                if key.modifiers.control {
                    Command::Child
                } else {
                    Command::Add
                },
                window,
                cx,
            ),
            "f2" => self.command(Command::Rename, window, cx),
            "delete" => self.command(Command::Delete, window, cx),
            "z" if key.modifiers.control => self.undo(window, cx),
            "n" if key.modifiers.control && key.modifiers.shift => {
                self.begin(Edit::NewSection, window, cx)
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn open_row_menu(
        &mut self,
        sel: Selection,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_valid_selection(sel) {
            return;
        }
        self.editing = None;
        if self.row_menu.as_ref().is_some_and(|m| m.0 == sel)
            || self.dismissed_menu_sel == Some(sel)
        {
            self.row_menu = None;
            self.dismissed_menu_sel = None;
            window.focus(&self.focus);
            cx.notify();
            return;
        }
        self.selected = Some(sel);
        let owner = cx.entity();
        let focus = self.focus.clone();
        let depth_limit = sel
            .1
            .is_some_and(|t| self.data.sections[sel.0].tasks[t].depth >= MAX_DEPTH);
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.action_context(focus);
            for (label, cmd) in [
                ("Add subtask", Command::Child),
                ("Rename", Command::Rename),
                ("Delete", Command::Delete),
            ] {
                if matches!(cmd, Command::Child) && (sel.1.is_none() || depth_limit) {
                    continue;
                }
                menu = menu.item(deferred_menu_item(label, None, &owner, move |v, w, cx| {
                    if v.is_valid_selection(sel) {
                        v.selected = Some(sel);
                        w.focus(&v.focus);
                        v.command(cmd, w, cx);
                    }
                }));
            }
            menu
        });
        let sub = cx.subscribe(&menu, move |v, _, _: &DismissEvent, cx| {
            v.row_menu = None;
            v.dismissed_menu_sel = Some(sel);
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |v, _| {
                    if v.dismissed_menu_sel == Some(sel) {
                        v.dismissed_menu_sel = None;
                    }
                });
            });
            cx.notify();
        });
        window.focus(&menu.read(cx).focus_handle(cx));
        self.row_menu = Some((sel, menu, position, sub));
        cx.notify();
    }

    fn disclosure_button(
        &self,
        flat_idx: usize,
        sel: Selection,
        collapsed: bool,
        tooltip: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Selection(s, task_index) = sel;
        let chevron = if collapsed {
            "icons/chevron-right.svg"
        } else {
            "icons/chevron-down.svg"
        };
        div()
            .id(("checklist-fold", flat_idx))
            .debug_selector(move || format!("checklist-fold-{s}-{task_index:?}"))
            .w(px(chrome::CHECKLIST_DISCLOSURE_WIDTH))
            .h(px(chrome::CHECKLIST_CONTROL_SIZE))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme::panel_hover()))
            .active(|s| s.bg(theme::selection()))
            .tooltip(text_tooltip(tooltip))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |v, _, w, cx| {
                v.editing = None;
                v.row_menu = None;
                v.selected = Some(sel);
                v.collapse(sel, cx);
                w.focus(&v.focus);
                cx.stop_propagation();
            }))
            .child(icon_svg(chevron, 12.0, theme::ash()))
    }

    fn menu(&self, flat_idx: usize, sel: Selection, cx: &mut Context<Self>) -> impl IntoElement {
        let Selection(s, task_index) = sel;
        div()
            .id(("checklist-menu", flat_idx))
            .debug_selector(move || format!("checklist-menu-{s}-{task_index:?}"))
            .size(px(chrome::CHECKLIST_CONTROL_SIZE))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(chrome::CONTROL_RADIUS))
            .cursor_pointer()
            .hover(|s| s.bg(theme::panel_hover()))
            .active(|s| s.bg(theme::selection()))
            .tooltip(text_tooltip(if sel.1.is_some() {
                "Reminder actions"
            } else {
                "Section actions"
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, e: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    v.open_row_menu(sel, e.position, w, cx);
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(icon_svg("icons/overflow.svg", 14.0, theme::ash()))
    }

    fn row(
        &self,
        flat_idx: usize,
        sel: Selection,
        progress: (usize, usize),
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Selection(s, task_index) = sel;
        let section = &self.data.sections[s];
        let task = task_index.map(|t| &section.tasks[t]);
        let is_section = task.is_none();
        let label = SharedString::from(task.map_or(&section.label, |t| &t.label).clone());
        let collapsed = task.map_or(section.collapsed, |t| t.collapsed);
        let selected = self.selected == Some(sel);
        let menu_open = self.row_menu.as_ref().is_some_and(|m| m.0 == sel);
        let done = task.is_some_and(|t| t.done);
        let inset = ROW_INSET + task.map_or(0.0, |t| t.depth as f32 * chrome::CHECKLIST_INDENT);
        let leading = if is_section {
            div()
                .w(px(chrome::CHECKLIST_DISCLOSURE_WIDTH))
                .flex_shrink_0()
                .text_align(gpui::TextAlign::Center)
                .text_size(px(10.0))
                .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                .font_family(theme::mono())
                .text_color(theme::ash())
                .child(format!("{:02}", s + 1))
                .into_any_element()
        } else {
            div()
                .w(px(chrome::CHECKLIST_DISCLOSURE_WIDTH))
                .h(px(chrome::CHECKLIST_CONTROL_SIZE))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .when(progress.1 > 0, |r| {
                    r.child(self.disclosure_button(
                        flat_idx,
                        sel,
                        collapsed,
                        "Expand or collapse subtasks · Left/Right",
                        cx,
                    ))
                })
                .into_any_element()
        };
        div()
            .id(("checklist-row", flat_idx))
            .group("checklist-row")
            .debug_selector(move || format!("checklist-row-{s}-{task_index:?}"))
            .h(px(if is_section {
                chrome::CHECKLIST_HEADING_HEIGHT
            } else {
                chrome::CHECKLIST_ROW_HEIGHT
            }))
            .relative()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(chrome::CHECKLIST_GAP))
            .pl(px(inset))
            .pr(px(4.0))
            .rounded(px(3.0))
            .when(is_section && s > 0, |r| r.mt(px(16.0)))
            .when(selected, |r| r.bg(theme::selection()))
            .when(!selected, |r| r.hover(|r| r.bg(theme::panel_hover())))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |v, _, w, cx| {
                v.editing = None;
                v.row_menu = None;
                v.selected = Some(sel);
                w.focus(&v.focus);
                cx.notify();
            }))
            .when(selected && focused, |r| r.child(focus_bar()))
            .child(leading)
            .when(!is_section, |r| {
                r.child(
                    div()
                        .id(("checklist-check", flat_idx))
                        .debug_selector(move || format!("checklist-check-{s}-{task_index:?}"))
                        .cursor_pointer()
                        .size(px(14.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(if done { theme::success() } else { theme::ash() })
                        .when(done, |r| r.bg(theme::success()))
                        .tooltip(text_tooltip(if done {
                            "Mark incomplete · Space"
                        } else {
                            "Complete reminder and subtasks · Space"
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.editing = None;
                            v.row_menu = None;
                            v.selected = Some(sel);
                            v.toggle(sel, cx);
                            w.focus(&v.focus);
                            cx.stop_propagation();
                        }))
                        .when(done, |r| {
                            r.child(icon_svg("icons/check.svg", 12.0, theme::floor()))
                        }),
                )
            })
            .child(
                div()
                    .id(("checklist-label", flat_idx))
                    .debug_selector(move || format!("checklist-label-{s}-{task_index:?}"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .line_height(px(if is_section {
                        28.0
                    } else {
                        chrome::CONTROL_LINE_HEIGHT
                    }))
                    .text_size(px(if is_section {
                        chrome::CHECKLIST_HEADING_SIZE
                    } else {
                        13.0
                    }))
                    .font_family(if is_section {
                        chrome::HEADING_FONT
                    } else {
                        chrome::CHROME_FONT
                    })
                    .text_color(if done { theme::smoke() } else { theme::bone() })
                    .when(done, |r| r.line_through())
                    .tooltip(text_tooltip(label.clone()))
                    .child(label),
            )
            .when(progress.1 > 0, |r| {
                r.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                        .flex_shrink_0()
                        .text_color(theme::ash())
                        .child(format!("{} / {}", progress.0, progress.1)),
                )
            })
            .when(is_section, |r| {
                r.child(self.disclosure_button(
                    flat_idx,
                    sel,
                    collapsed,
                    "Expand or collapse section · Left/Right",
                    cx,
                ))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .when(!selected && !menu_open, |s| s.invisible())
                    .group_hover("checklist-row", |s| s.visible())
                    .child(self.menu(flat_idx, sel, cx)),
            )
            .into_any_element()
    }

    fn empty_hint(&self) -> impl IntoElement {
        let no_sections = self.data.sections.is_empty();
        div()
            .flex()
            .flex_col()
            .justify_center()
            .font_family(chrome::CHROME_FONT)
            .text_size(px(12.0))
            .line_height(px(18.0))
            .text_color(theme::ash())
            .when(no_sections, |h| {
                h.px(px(ROW_INSET)).pt(px(4.0)).pb(px(8.0)).child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                        .text_color(theme::bone())
                        .child("No reminders yet"),
                )
            })
            .when(!no_sections, |h| {
                h.h(px(chrome::CHECKLIST_ROW_HEIGHT))
                    .pl(px(chrome::CHECKLIST_TEXT_INSET))
            })
            .child("Keep the next thing to do here.")
    }

    fn editor(&self, edit: Edit, cx: &mut Context<Self>) -> AnyElement {
        let (caption, _, glyph, save_tip) = edit_meta(edit);
        let ctrl = chrome::CHECKLIST_CONTROL_SIZE;
        div()
            .id("checklist-editor")
            .track_focus(&self.editor_focus)
            .mt(px(4.0))
            .pr(px(4.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                if v.editing.take().is_some() {
                    cx.notify();
                }
            }))
            .when_some(caption, |el, cap| {
                el.child(
                    detail_text(cap)
                        .pl(px(chrome::CHECKLIST_TEXT_INSET))
                        .pt(px(4.0))
                        .font_family(chrome::CHROME_FONT),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(chrome::CHECKLIST_GAP))
                    .pl(px(ROW_INSET
                        + chrome::CHECKLIST_DISCLOSURE_WIDTH
                        + chrome::CHECKLIST_GAP))
                    .child(icon_svg(glyph, 14.0, theme::ash()))
                    .child(
                        div()
                            .id("checklist-editor-input")
                            .debug_selector(|| "checklist-editor-input".into())
                            .flex_1()
                            .min_w_0()
                            .child(
                                Input::new(&self.input)
                                    .appearance(false)
                                    .bordered(false)
                                    .px_0()
                                    .py_0()
                                    .h(px(chrome::CHECKLIST_ROW_HEIGHT))
                                    .font_family(chrome::CHROME_FONT)
                                    .text_size(px(13.0)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                icon_button(
                                    "checklist-save",
                                    "icons/queue-return.svg",
                                    14.0,
                                    ctrl,
                                    true,
                                )
                                .tooltip(text_tooltip(save_tip))
                                .on_click(cx.listener(|v, _, w, cx| v.submit(w, cx))),
                            )
                            .child(
                                icon_button(
                                    "checklist-cancel",
                                    "icons/close.svg",
                                    12.0,
                                    ctrl,
                                    true,
                                )
                                .tooltip(text_tooltip("Cancel · Escape"))
                                .on_click(cx.listener(
                                    |v, _, w, cx| {
                                        v.cancel_edit(w, cx);
                                    },
                                )),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn footer(&self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                footer_action(
                    "checklist-add",
                    "Add a reminder",
                    "Enter",
                    "Add a reminder · Enter · Ctrl+Enter adds a subtask",
                )
                .mt(px(4.0))
                .when(focused && self.selected.is_none(), |el| {
                    el.border_color(theme::focus())
                })
                .on_click(cx.listener(|v, _, w, cx| v.command(Command::Add, w, cx))),
            )
            .child(
                footer_action(
                    "checklist-add-section",
                    "New section",
                    "Ctrl+Shift+N",
                    "Add a section · Ctrl+Shift+N",
                )
                .mt(px(12.0))
                .on_click(cx.listener(|v, _, w, cx| v.begin(Edit::NewSection, w, cx))),
            )
            .into_any_element()
    }

    /// Docked below the list so the notice never covers reminders or shifts them.
    fn undo_bar(&self, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("checklist-undo-bar")
            .flex_shrink_0()
            .h(px(40.0))
            .pl(px(16.0))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .border_t_1()
            .border_color(theme::edge())
            .bg(theme::chrome())
            .font_family(chrome::CHROME_FONT)
            .text_size(px(13.0))
            .text_color(theme::bone())
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                button(
                    "checklist-undo",
                    "Undo",
                    ButtonVariant::Quiet,
                    28.0,
                    8.0,
                    true,
                )
                .text_color(theme::bone())
                .tooltip(text_tooltip("Undo · Ctrl+Z"))
                .on_click(cx.listener(|v, _, w, cx| v.undo(w, cx))),
            )
            .child(
                icon_button(
                    "checklist-undo-dismiss",
                    "icons/close.svg",
                    12.0,
                    28.0,
                    true,
                )
                .tooltip(text_tooltip("Dismiss"))
                .on_click(cx.listener(|v, _, w, cx| {
                    v.deleted = None;
                    w.focus(&v.focus);
                    cx.notify();
                })),
            )
    }
}

/// `(caption, placeholder, leading_icon, save_tooltip)` for each edit mode.
fn edit_meta(
    edit: Edit,
) -> (
    Option<&'static str>,
    &'static str,
    &'static str,
    &'static str,
) {
    match edit {
        Edit::Add(_, Some(_)) => (
            Some("New subtask"),
            "Add a subtask…",
            "icons/plus.svg",
            "Add subtask · Enter",
        ),
        Edit::Add(..) => (
            None,
            "Add a reminder…",
            "icons/plus.svg",
            "Add reminder · Enter",
        ),
        Edit::Task(..) => (
            Some("Rename reminder"),
            "Rename reminder",
            "icons/pencil.svg",
            "Save name · Enter",
        ),
        Edit::Section(_) => (
            Some("Rename section"),
            "Rename section",
            "icons/pencil.svg",
            "Save name · Enter",
        ),
        Edit::NewSection => (
            Some("New section"),
            "Name the section…",
            "icons/plus.svg",
            "Create section · Enter",
        ),
    }
}

/// Footer action lined up with the checkbox column, with its shortcut spelled out.
fn footer_action(
    id: &'static str,
    label: &'static str,
    shortcut: &'static str,
    tooltip: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .group(id)
        .debug_selector(move || id.into())
        .h(px(chrome::CHECKLIST_ROW_HEIGHT))
        .flex()
        .items_center()
        .gap(px(chrome::CHECKLIST_GAP))
        // The 1px border sits inside the box, so trim the inset to keep labels aligned.
        .pl(px(ROW_INSET - 1.0))
        .pr(px(8.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .font_family(chrome::CHROME_FONT)
        .text_size(px(13.0))
        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
        .text_color(theme::ash())
        .tab_index(0)
        .cursor_pointer()
        .hover(|s| s.bg(theme::panel_hover()))
        .active(|s| s.bg(theme::selection()))
        .focus_visible(|s| s.border_color(theme::focus()).text_color(theme::bone()))
        .tooltip(text_tooltip(tooltip))
        .child(
            div()
                .w(px(chrome::CHECKLIST_DISCLOSURE_WIDTH))
                .flex_shrink_0(),
        )
        .child(
            icon_svg("icons/plus.svg", 14.0, theme::ash())
                .group_hover(id, |s| s.text_color(theme::bone())),
        )
        .child(hover_label(id, label))
        .child(
            div()
                .ml_auto()
                .flex_shrink_0()
                .text_size(px(11.0))
                .opacity(0.7)
                .child(hover_label(id, shortcut)),
        )
}

impl Render for ChecklistView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let rows: Vec<AnyElement> = self
            .visible_rows
            .iter()
            .enumerate()
            .map(|(flat_idx, &row)| {
                let counts = row
                    .1
                    .and_then(|t| self.progress.get(row.0)?.get(t).copied())
                    .unwrap_or((0, 0));
                self.row(flat_idx, row, counts, focused, cx)
            })
            .collect();
        let footer = match self.editing {
            Some(edit) => self.editor(edit, cx),
            None => self.footer(focused, cx),
        };
        div()
            .id("project-checklist")
            .debug_selector(|| "project-checklist".into())
            .track_focus(&self.focus)
            .key_context("Checklist")
            .tab_index(0)
            .tab_group()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .text_color(theme::bone())
            .border_l_1()
            .border_color(theme::edge())
            .on_action(
                cx.listener(|v, _: &IndentReminder, w, cx| v.handle_indent(Command::Indent, w, cx)),
            )
            .on_action(
                cx.listener(|v, _: &OutdentReminder, w, cx| {
                    v.handle_indent(Command::Outdent, w, cx)
                }),
            )
            .on_action(cx.listener(|v, _: &gpui_component::input::Enter, _, cx| {
                // Single-line Input propagates Enter after emitting PressEnter.
                if v.editing.is_some() {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|v, _: &gpui_component::input::Escape, w, cx| {
                if v.cancel_edit(w, cx) {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .id("checklist-scroll")
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .p(px(12.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, w, cx| {
                            v.selected = None;
                            v.editing = None;
                            v.row_menu = None;
                            w.focus(&v.focus);
                            cx.notify();
                        }),
                    )
                    .children(rows)
                    .when(self.no_reminders, |body| body.child(self.empty_hint()))
                    .child(footer),
            )
            .when_some(self.deleted, |panel, label| {
                panel.child(self.undo_bar(label, cx))
            })
            .children(self.row_menu.as_ref().map(|(_, menu, pos, _)| {
                let el = div()
                    .id("checklist-context-menu")
                    .debug_selector(|| "checklist-context-menu".into())
                    .child(menu.clone());
                deferred(
                    anchored()
                        .position(*pos)
                        .snap_to_window_with_margin(px(8.0))
                        .child(el),
                )
                .with_priority(1)
            }))
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::services::checklist::{Checklist, Section};

    fn sample_checklist() -> Checklist {
        let mut s = Section::new("Work".into());
        let parent = s.add("Parent task".into(), None);
        s.add("Child task".into(), Some(parent));
        Checklist { sections: vec![s] }
    }

    #[gpui::test]
    async fn checklist_escape_deselects_and_collapse_moves_selection_off_hidden_child(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.update(ChecklistView::bind_keys);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<ChecklistView>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_init = std::rc::Rc::clone(&slot);
        let (_, vcx) = cx.add_window_view(move |w, cx| {
            let view = cx.new(|cx| ChecklistView::new(sample_checklist(), w, cx));
            *slot_init.borrow_mut() = Some(view.clone());
            gpui_component::Root::new(view, w, cx)
        });
        let view = slot.borrow().clone().unwrap();

        vcx.update_window_entity(&view, |v, w, cx| {
            // Select the nested child (section 0, task 1), then collapse its parent (section 0, task 0).
            v.selected = Some(Selection(0, Some(1)));
            v.collapse(Selection(0, Some(0)), cx);
            assert_eq!(v.selected, Some(Selection(0, Some(0))));

            // Focusing and pressing Escape clears row selection.
            w.focus(&v.focus);
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();

        vcx.read_entity(&view, |v, _| {
            assert_eq!(v.selected, None);
        });

        // Verify ChecklistView is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        vcx.update(|w, _| w.focus_next());
        vcx.update_window_entity(&view, |v, w, _| {
            assert!(v.focus.is_focused(w));
        });
    }

    #[gpui::test]
    async fn checklist_submit_keeps_focus_on_input_and_row_menu_keeps_menu_focus(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.update(ChecklistView::bind_keys);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<ChecklistView>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_init = std::rc::Rc::clone(&slot);
        let (_, vcx) = cx.add_window_view(move |w, cx| {
            let view = cx.new(|cx| ChecklistView::new(sample_checklist(), w, cx));
            *slot_init.borrow_mut() = Some(view.clone());
            gpui_component::Root::new(view, w, cx)
        });
        let view = slot.borrow().clone().unwrap();

        vcx.update_window_entity(&view, |v, w, cx| {
            v.begin(Edit::Add(0, None), w, cx);
            v.input
                .update(cx, |i, cx| i.set_value("Another task", w, cx));
            // Simulate focus moving off input (e.g. clicking Save button) before submit runs.
            w.focus(&v.focus);
            v.submit(w, cx);
            assert!(v.editing.is_some());
            assert!(v.input.read(cx).focus_handle(cx).is_focused(w));
        });

        vcx.update_window_entity(&view, |v, w, cx| {
            v.open_row_menu(
                Selection(0, Some(0)),
                gpui::point(px(20.0), px(20.0)),
                w,
                cx,
            );
            assert!(v.editing.is_none());
            let (_, menu, _, _) = v.row_menu.as_ref().expect("row menu should be open");
            assert!(menu.read(cx).focus_handle(cx).is_focused(w));
            assert!(!v.focus.is_focused(w));
        });
    }
}
