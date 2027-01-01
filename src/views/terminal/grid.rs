//! Pane grid for the terminal view: panes, resizable dividers, drag-and-drop,
//! and the layout picker.

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, DragMoveEvent, IntoElement, KeyDownEvent,
    MouseButton, Pixels, Render, Rgba, SharedString, Window, div, prelude::*, px, relative,
};

use super::{
    DropdownKind, MAX_TERMINAL_TABS, TabEntry, TerminalPanelEvent, TerminalView, WorkspaceTab,
    chrome_pill, close_btn, close_x, fill_layer, flex_fill, option_row, popup_trigger,
    status_badge, tab_surface, trunc,
};
use crate::services::terminal_grid::{self, Axis, Direction, SHAPES, TerminalGrid};
use crate::theme::{self, terminal_manager as chrome};
use crate::views::controls::{
    FocusVisible, action_button, check_mark, icon_svg, lazy_tooltip, text_tooltip,
};
use crate::views::terminal_manager::attention_mark;

pub(super) const SHAPE_LABELS: [&str; SHAPES.len()] = [
    "Single pane",
    "Two columns",
    "Two rows",
    "Three columns",
    "Three rows",
    "2 × 2 grid",
];
const KEY_STEP: f32 = 0.02;
const KEY_MIN_FRACTION: f32 = 0.15;

/// A tab being moved between panes, from the tab strip or a pane title bar.
#[derive(Clone)]
pub(super) struct PaneDrag(
    pub(super) u64,
    pub(super) SharedString,
    pub(super) &'static str,
);

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let el = chrome_pill().h(px(chrome::CONTROL_HEIGHT)).max_w(px(240.0));
        let el = el
            .px(px(chrome::INSET))
            .gap(px(chrome::COMPACT_GAP))
            .text_size(px(12.0));
        el.child(icon_svg(self.2, chrome::ICON_SIZE, theme::focus()))
            .child(div().min_w_0().truncate().child(self.1.clone()))
    }
}

#[derive(Clone, Copy)]
struct DividerDrag(Axis, usize);

struct DividerGhost;

impl Render for DividerGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(super) fn layout_label(cols: u8, rows: u8) -> &'static str {
    SHAPES
        .iter()
        .position(|s| *s == (cols, rows))
        .map_or("Custom grid", |i| SHAPE_LABELS[i])
}

impl TerminalView {
    pub(crate) fn grid_snapshot(&self) -> TerminalGrid {
        self.grid.clone()
    }

    pub(crate) fn restore_grid(&mut self, grid: TerminalGrid, cx: &mut Context<Self>) {
        self.grid = grid;
        let ids = self.tab_ids();
        self.cells.clear();
        terminal_grid::reconcile(&mut self.cells, self.grid.cell_count(), &ids, None);
        if let Some(id) = self
            .tabs
            .get(self.active)
            .map(|t| t.id)
            .filter(|id| !self.is_shown(*id))
            && let Some(last) = self.cells.last_mut()
        {
            *last = Some(id);
        }
        cx.notify();
    }

    pub(super) fn tab_ids(&self) -> Vec<u64> {
        self.tabs
            .iter()
            .filter(|t| self.worker_owner(t.id).is_none())
            .map(|t| t.id)
            .collect()
    }

    pub(super) fn sync_cells(&mut self) {
        let ids = self.tab_ids();
        let active = self.tabs.get(self.active).map(|t| t.id);
        terminal_grid::reconcile(&mut self.cells, self.grid.cell_count(), &ids, active);
    }

    pub(super) fn is_shown(&self, id: u64) -> bool {
        self.cells.contains(&Some(id))
    }

    pub(super) fn focused_cell(&self) -> usize {
        self.tabs
            .get(self.active)
            .and_then(|t| self.cells.iter().position(|c| *c == Some(t.id)))
            .unwrap_or(0)
    }

    pub(super) fn show_tab(&mut self, id: u64) {
        if self.is_shown(id) {
            return;
        }
        let slot = self
            .cells
            .iter()
            .position(Option::is_none)
            .unwrap_or_else(|| self.focused_cell());
        if let Some(cell) = self.cells.get_mut(slot) {
            *cell = Some(id);
        }
    }

    fn set_grid_shape(&mut self, cols: u8, rows: u8, w: &mut Window, cx: &mut Context<Self>) {
        let open = &mut self.dropdowns[DropdownKind::LayoutMenu as usize].open;
        let was_open = std::mem::replace(open, false);
        let changed = self.grid.set_shape(cols, rows);
        if changed {
            self.sync_cells();
            self.fill_empty_panes(cx);
            cx.emit(TerminalPanelEvent::LayoutChanged);
        }
        self.focus(w, cx);
        if changed || was_open {
            cx.notify();
        }
    }

    pub(super) fn fill_empty_panes(&mut self, cx: &mut Context<Self>) {
        while let Some(slot) = self.cells.iter().position(Option::is_none) {
            let Some(id) = self.spawn_terminal(cx) else {
                break;
            };
            self.cells[slot] = Some(id);
        }
    }

    fn activate_pane(&mut self, idx: usize, force: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.cells.get(idx).copied().flatten() else {
            return;
        };
        if self.tabs.get(self.active).is_some_and(|t| t.id == id) {
            if force {
                self.focus(w, cx);
            }
        } else {
            self.select_tab(id, w, cx);
        }
    }

    fn move_pane(&mut self, idx: usize, dir: Direction, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(target), Some(tab)) = (
            self.grid.neighbor(idx, dir),
            self.cells.get(idx).copied().flatten(),
        ) else {
            return;
        };
        terminal_grid::place(&mut self.cells, target, tab);
        self.select_tab(tab, w, cx);
        if let Some(handle) = self.pane_focus.get(target) {
            w.focus(handle);
        }
    }

    fn add_terminal_to_pane(&mut self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.spawn_terminal(cx) else {
            return;
        };
        if let Some(cell) = self.cells.get_mut(idx) {
            *cell = Some(id);
        }
        self.select_tab(id, w, cx);
    }

    fn drag_divider(
        &mut self,
        DividerDrag(axis, boundary): DividerDrag,
        ev: &gpui::MouseMoveEvent,
        grid: Bounds<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.pressed_button != Some(MouseButton::Left) {
            self.finish_resize(cx);
            return;
        }
        let (off, ext, min, cur) = match axis {
            Axis::Column => (
                ev.position.x - grid.left(),
                grid.size.width,
                chrome::MIN_PANE_WIDTH,
                CursorStyle::ResizeLeftRight,
            ),
            Axis::Row => (
                ev.position.y - grid.top(),
                grid.size.height,
                chrome::MIN_PANE_HEIGHT,
                CursorStyle::ResizeUpDown,
            ),
        };
        cx.set_active_drag_cursor_style(cur, w);
        let ext = f32::from(ext);
        if ext > 0.0
            && self
                .grid
                .move_divider(axis, boundary, f32::from(off) / ext, min / ext)
        {
            self.grid_resized = true;
            cx.notify();
        }
    }

    fn finish_resize(&mut self, cx: &mut Context<Self>) {
        if self.grid_resized {
            self.grid_resized = false;
            cx.emit(TerminalPanelEvent::LayoutChanged);
        }
    }

    fn emit_grid_change(&mut self, changed: bool, cx: &mut Context<Self>) {
        if changed {
            cx.emit(TerminalPanelEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub(super) fn pane_grid(&self, entries: &[TabEntry], cx: &mut Context<Self>) -> AnyElement {
        let (cols, rows) = (self.grid.column_fractions(), self.grid.row_fractions());
        let focused = self.focused_cell();
        let row_els: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(r, &h)| {
                let panes: Vec<_> = cols
                    .iter()
                    .enumerate()
                    .map(|(c, &w)| {
                        let idx = r * cols.len() + c;
                        let id = self.cells[idx];
                        let entry = id.and_then(|id| entries.iter().find(|e| e.id == id));
                        let tab = id.and_then(|id| self.tabs.iter().find(|t| t.id == id));
                        let edges = (c + 1 < cols.len(), r + 1 < rows.len());
                        self.pane(idx, w, edges, idx == focused, entry, tab, cx)
                    })
                    .collect();
                div()
                    .w_full()
                    .h(relative(h))
                    .flex()
                    .flex_row()
                    .children(panes)
                    .into_any_element()
            })
            .collect();
        let mut dividers = Vec::new();
        for (axis, fracs) in [(Axis::Column, &*cols), (Axis::Row, &*rows)] {
            let mut total = 0.0;
            for (b, &f) in fracs[..fracs.len().saturating_sub(1)].iter().enumerate() {
                total += f;
                dividers.push(self.divider(axis, b, total, cx));
            }
        }
        flex_fill()
            .id("pane-grid")
            .relative()
            .on_drag_move(cx.listener(|v, e: &DragMoveEvent<DividerDrag>, w, cx| {
                v.drag_divider(*e.drag(cx), &e.event, e.bounds, w, cx);
            }))
            .capture_any_mouse_up(cx.listener(|v, _, _, cx| v.finish_resize(cx)))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.finish_resize(cx)),
            )
            .child(fill_layer().flex().flex_col().children(row_els))
            .children(dividers)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn pane(
        &self,
        index: usize,
        width: f32,
        (right_edge, bottom_edge): (bool, bool),
        focused: bool,
        entry: Option<&TabEntry>,
        tab: Option<&WorkspaceTab>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drag = entry.map(|e| PaneDrag(e.id, e.label.clone(), e.icon));
        let tip_base = entry.map(|e| e.tooltip.clone());
        let bg = if focused {
            theme::canvas()
        } else {
            theme::floor()
        };
        let h = tab_surface(("pane-header", index), focused, false).group("pane-header");
        let h = h
            .track_focus(&self.pane_focus[index])
            .h(px(chrome::PANE_HEADER_HEIGHT));
        let h = h
            .px(px(chrome::COMPACT_GAP))
            .gap(px(chrome::SMALL_GAP))
            .bg(bg);
        let h = h.font_family(chrome::CHROME_FONT).text_size(px(11.5));
        let h = h.line_height(px(chrome::DETAIL_LINE_HEIGHT));
        let header = h
            .debug_selector(move || format!("pane-header-{index}"))
            .when(entry.is_some(), |h| h.cursor(CursorStyle::OpenHand))
            .tooltip(lazy_tooltip(move || match &tip_base {
                Some(tip) => tip.format(Some("Drag to move · Alt+Arrows")),
                None => "Empty pane".into(),
            }))
            .on_click(cx.listener(move |v, _, w, cx| v.activate_pane(index, true, w, cx)))
            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                if !e.keystroke.modifiers.alt {
                    return;
                }
                let dir = match e.keystroke.key.as_str() {
                    "left" => Direction::Left,
                    "right" => Direction::Right,
                    "up" => Direction::Up,
                    "down" => Direction::Down,
                    _ => return,
                };
                v.move_pane(index, dir, w, cx);
                cx.stop_propagation();
            }))
            .when_some(drag, |h, d| {
                h.on_drag(d, |d, _, _, cx| cx.new(|_| d.clone()))
            })
            .when_some(entry, |h, entry| {
                let id = entry.id;
                let close = close_btn(
                    ("pane-close", index),
                    chrome::PANE_CLOSE_SIZE,
                    Some("pane-header"),
                    focused,
                )
                .group("pane-close")
                .tab_index(0)
                .focus_visible(|b| b.visible().bg(theme::panel_hover()))
                .tooltip(text_tooltip("Close pane"))
                .on_click(cx.listener(move |v, _, w, cx| {
                    cx.stop_propagation();
                    v.close_tab(id, w, cx);
                }))
                .child(close_x("pane-close", theme::ash(), theme::bone()));
                let ic = if focused {
                    theme::focus()
                } else {
                    theme::ash()
                };
                h.on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |v, _, w, cx| {
                        cx.stop_propagation();
                        v.close_tab(id, w, cx);
                    }),
                )
                .child(icon_svg(entry.icon, 14.0, ic))
                .child(trunc(entry.label.clone()))
                .when(entry.attention, |h| h.child(attention_mark()))
                .when_some(entry.status.clone(), |h, (s, c)| {
                    h.child(status_badge(s, c))
                })
                .child(close)
            })
            .when(entry.is_none(), |h| h.child(trunc("Empty pane")));
        let body = match tab {
            Some(tab) => flex_fill()
                .capture_any_mouse_down(
                    cx.listener(move |v, _, w, cx| v.activate_pane(index, false, w, cx)),
                )
                .child(self.agent_content(tab, cx))
                .into_any_element(),
            None => self.empty_pane(index, cx),
        };
        let p = div()
            .id(("pane", index))
            .relative()
            .w(relative(width))
            .h_full();
        let p = p
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_color(theme::edge());
        p.debug_selector(move || format!("pane-{index}"))
            .when(right_edge, |p| p.border_r_1())
            .when(bottom_edge, |p| p.border_b_1())
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn empty_pane(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let can_add = self.terminal_count() < MAX_TERMINAL_TABS;
        let center = flex_fill()
            .flex()
            .flex_col()
            .items_center()
            .justify_center();
        let center = center
            .gap(px(chrome::GAP))
            .bg(theme::canvas())
            .text_color(theme::ash());
        let hint = div()
            .text_size(px(chrome::DETAIL_TEXT_SIZE))
            .text_color(theme::smoke());
        center
            .child(icon_svg(
                "icons/terminal.svg",
                chrome::ICON_SIZE,
                theme::ash(),
            ))
            .child("Nothing in this pane")
            .when(can_add, |p| {
                p.child(
                    action_button(("pane-new-terminal", index), "New terminal", true).on_click(
                        cx.listener(move |v, _, w, cx| v.add_terminal_to_pane(index, w, cx)),
                    ),
                )
            })
            .child(hint.child("or drag a tab here"))
            .into_any_element()
    }

    fn divider(&self, axis: Axis, boundary: usize, at: f32, cx: &mut Context<Self>) -> AnyElement {
        let col = axis == Axis::Column;
        let half = chrome::DIVIDER_HIT / 2.0;
        let (id, kind, before, after, tip) = if col {
            (
                "column-divider",
                "column",
                "left",
                "right",
                "Resize panes · Left/Right arrows · Home to equalize",
            )
        } else {
            (
                "row-divider",
                "row",
                "up",
                "down",
                "Resize panes · Up/Down arrows · Home to equalize",
            )
        };
        let d = div().id((id, boundary)).absolute().occlude().tab_index(0);
        d.debug_selector(move || format!("{kind}-divider-{boundary}"))
            .when(col, |d| {
                let v = d.top_0().bottom_0().left(relative(at)).ml(px(-half));
                v.w(px(chrome::DIVIDER_HIT))
                    .cursor(CursorStyle::ResizeLeftRight)
            })
            .when(!col, |d| {
                let h = d.left_0().right_0().top(relative(at)).mt(px(-half));
                h.h(px(chrome::DIVIDER_HIT))
                    .cursor(CursorStyle::ResizeUpDown)
            })
            .hover(|d| d.bg(theme::tint(theme::focus(), 0.45)))
            .active(|d| d.bg(theme::tint(theme::focus(), 0.7)))
            .focus_visible(|d| d.bg(theme::focus()))
            .tooltip(text_tooltip(tip))
            .on_drag(DividerDrag(axis, boundary), |_, _, _, cx| {
                cx.new(|_| DividerGhost)
            })
            .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                if e.click_count() == 2 {
                    let changed = v.grid.equalize(axis);
                    v.emit_grid_change(changed, cx);
                }
            }))
            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, _, cx| {
                let changed = match e.keystroke.key.as_str() {
                    "home" => v.grid.equalize(axis),
                    k if k == before => {
                        v.grid
                            .nudge_divider(axis, boundary, -KEY_STEP, KEY_MIN_FRACTION)
                    }
                    k if k == after => {
                        v.grid
                            .nudge_divider(axis, boundary, KEY_STEP, KEY_MIN_FRACTION)
                    }
                    _ => return,
                };
                v.emit_grid_change(changed, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    pub(super) fn layout_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.dropdowns[DropdownKind::LayoutMenu as usize].open;
        let (cols, rows) = self.grid.shape();
        let label = layout_label(cols, rows);
        let color = if open { theme::bone() } else { theme::ash() };
        let trigger = popup_trigger("layout-picker", open)
            .debug_selector(|| "layout-picker".into())
            .tooltip(lazy_tooltip(move || {
                format!("Pane layout · {label}").into()
            }))
            .on_click(cx.listener(|v, _, w, cx| {
                let next = !v.dropdowns[DropdownKind::LayoutMenu as usize].open;
                v.set_dropdown_open(DropdownKind::LayoutMenu, next, w, cx);
            }))
            .child(layout_glyph(cols, rows, color, true));
        self.dropdown_host(DropdownKind::LayoutMenu, trigger, Self::layout_menu, cx)
            .into_any_element()
    }

    fn layout_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.grid.shape();
        self.dropdown_menu(
            "layout-menu",
            DropdownKind::LayoutMenu,
            chrome::MENU_WIDTH,
            cx,
        )
        .debug_selector(|| "layout-menu".into())
        .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
            let n = SHAPES.len();
            match e.keystroke.key.as_str() {
                "up" | "down" => {
                    let step = if e.keystroke.key == "up" { n - 1 } else { 1 };
                    v.layout_menu_selected = (v.layout_menu_selected + step) % n;
                    cx.notify();
                }
                "enter" | "space" => {
                    let (c, r) = SHAPES[v.layout_menu_selected];
                    v.set_grid_shape(c, r, w, cx);
                }
                "escape" => v.set_dropdown_open(DropdownKind::LayoutMenu, false, w, cx),
                _ => return,
            }
            cx.stop_propagation();
        }))
        .children(SHAPES.into_iter().zip(SHAPE_LABELS).enumerate().map(
            |(i, ((cols, rows), label))| {
                let sel = i == self.layout_menu_selected;
                option_row(("layout-choice", i), sel)
                    .debug_selector(move || format!("layout-choice-{i}"))
                    .px(px(chrome::COMPACT_GAP))
                    .when(sel, |r| r.border_color(theme::focus()))
                    .on_click(cx.listener(move |v, _, w, cx| v.set_grid_shape(cols, rows, w, cx)))
                    .child(layout_glyph(cols, rows, theme::ash(), false))
                    .child(div().flex_1().min_w_0().child(label))
                    .when((cols, rows) == current, |r| r.child(check_mark()))
            },
        ))
        .into_any_element()
    }
}

fn layout_glyph(cols: u8, rows: u8, color: Rgba, split_hint: bool) -> impl IntoElement {
    let f = div()
        .relative()
        .w(px(chrome::LAYOUT_GLYPH_WIDTH))
        .h(px(chrome::LAYOUT_GLYPH_HEIGHT));
    let f = f
        .flex_shrink_0()
        .rounded(px(2.0))
        .border_1()
        .border_color(color);
    f.when(split_hint && cols == 1 && rows == 1, |f| {
        let tick = theme::tint(color, 0.55);
        let m = || {
            div()
                .absolute()
                .left(relative(0.5))
                .w(px(1.0))
                .h(px(3.0))
                .bg(tick)
        };
        f.child(m().top(px(2.0))).child(m().bottom(px(2.0)))
    })
    .children((1..cols).map(|c| {
        let l = div().absolute().top_0().bottom_0().w(px(1.0)).bg(color);
        l.left(relative(f32::from(c) / f32::from(cols)))
    }))
    .children((1..rows).map(|r| {
        let l = div().absolute().left_0().right_0().h(px(1.0)).bg(color);
        l.top(relative(f32::from(r) / f32::from(rows)))
    }))
}
