//! Drag-to-snap for tabs: pane side-zones open rows/columns, a tray offers whole
//! layouts, and a cached preview shows the exact drop outcome.

use gpui::{
    AnyElement, Bounds, Context, Div, DragMoveEvent, IntoElement, MouseButton, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Task, Window, div, prelude::*, px, relative,
};

use super::grid::{PaneDrag, layout_label};
use super::{TerminalPanelEvent, TerminalView, chrome_pill, fill_layer, flex_fill};
use crate::services::terminal_grid::{
    Arrangement, DropTarget, SHAPES, SideZones, arrange, track_span,
};
use crate::theme::{self, terminal_manager as chrome};

const SIDES: SideZones = SideZones {
    fraction: chrome::SNAP_SIDE_FRACTION,
    min: chrome::SNAP_SIDE_MIN,
    max: chrome::SNAP_SIDE_MAX,
    hold: chrome::SNAP_HOLD,
};
const TRAY_INSET: f32 = 1.0 + chrome::SNAP_TRAY_PAD;
const TRAY_W: f32 = SHAPES.len() as f32 * chrome::SNAP_THUMB_WIDTH
    + (SHAPES.len() - 1) as f32 * chrome::SNAP_THUMB_GAP
    + 2.0 * TRAY_INSET;
const TRAY_H: f32 =
    chrome::SNAP_THUMB_HEIGHT + chrome::SNAP_TRAY_GAP + chrome::SNAP_TRAY_FOOTER + 2.0 * TRAY_INSET;
const TRAY_MARGIN: f32 = 16.0;
const TRAY_CLEARANCE: f32 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Aim {
    Edge,
    Tray,
}

/// Active tab snap drag, caching the resolved `Arrangement` whenever `target` changes.
pub(super) struct SnapDrag {
    tab: u64,
    bounds: Bounds<Pixels>,
    pointer: Point<Pixels>,
    resolved: Option<(DropTarget, Arrangement)>,
    engaged: Option<Aim>,
    dwell: Option<(Aim, Task<()>)>,
}

impl SnapDrag {
    fn coords(&self) -> ((f32, f32), (f32, f32)) {
        (
            (f32::from(self.pointer.x), f32::from(self.pointer.y)),
            (
                f32::from(self.bounds.size.width),
                f32::from(self.bounds.size.height),
            ),
        )
    }
}

fn tray_origin(area: (f32, f32)) -> Option<(f32, f32)> {
    let fits = area.0 >= TRAY_W + 2.0 * TRAY_MARGIN
        && area.1 >= chrome::SNAP_TRAY_TOP + TRAY_H + TRAY_CLEARANCE;
    fits.then(|| ((area.0 - TRAY_W) / 2.0, chrome::SNAP_TRAY_TOP))
}

fn tray_hit(pt: (f32, f32), area: (f32, f32), reach: f32) -> Option<Option<DropTarget>> {
    let (tx, ty) = tray_origin(area)?;
    let (x, y) = (pt.0 - tx, pt.1 - ty);
    if x < -reach || y < -reach || x >= TRAY_W + reach || y >= TRAY_H + reach {
        return None;
    }
    let step = chrome::SNAP_THUMB_WIDTH + chrome::SNAP_THUMB_GAP;
    let cell = SHAPES.iter().enumerate().find_map(|(i, &(cols, rows))| {
        let (dx, dy) = (x - (TRAY_INSET + i as f32 * step), y - TRAY_INSET);
        ((0.0..chrome::SNAP_THUMB_WIDTH).contains(&dx)
            && (0.0..chrome::SNAP_THUMB_HEIGHT).contains(&dy))
        .then(|| {
            let c = ((dx / chrome::SNAP_THUMB_WIDTH * f32::from(cols)) as usize)
                .min(usize::from(cols) - 1);
            let r = ((dy / chrome::SNAP_THUMB_HEIGHT * f32::from(rows)) as usize)
                .min(usize::from(rows) - 1);
            DropTarget::Layout {
                cols,
                rows,
                cell: r * usize::from(cols) + c,
            }
        })
    });
    Some(cell)
}

fn position_label(shape: (u8, u8), cell: usize) -> &'static str {
    match shape {
        (1, 1) => "Whole area",
        (2, 1) => ["Left half", "Right half"][cell.min(1)],
        (1, 2) => ["Top half", "Bottom half"][cell.min(1)],
        (3, 1) => ["Left third", "Middle third", "Right third"][cell.min(2)],
        (1, 3) => ["Top third", "Middle third", "Bottom third"][cell.min(2)],
        (2, 2) => ["Top left", "Top right", "Bottom left", "Bottom right"][cell.min(3)],
        _ => "Pane",
    }
}

fn rel_box(left: f32, top: f32, width: f32, height: f32) -> Div {
    let pos = div().absolute().left(relative(left)).top(relative(top));
    pos.w(relative(width)).h(relative(height))
}

impl TerminalView {
    fn refresh_snap(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mut snap) = self.snap.take() else {
            return false;
        };
        let (pt, area) = snap.coords();
        let ids = self.tab_ids();
        let resolve =
            |t| arrange(t, self.grid.shape(), &self.cells, snap.tab, &ids).map(|a| (t, a));
        let pane_under = || {
            resolve(DropTarget::Pane(
                self.grid.cell_at(pt.0 / area.0, pt.1 / area.1),
            ))
        };
        let prev = snap.resolved.map(|r| r.0);
        let reach = if snap.engaged == Some(Aim::Tray) {
            chrome::SNAP_HOLD
        } else {
            0.0
        };
        let (aim, target) = if let Some(over) = tray_hit(pt, area, reach) {
            let kept = prev.filter(|t| {
                snap.engaged == Some(Aim::Tray) && matches!(t, DropTarget::Layout { .. })
            });
            (Some(Aim::Tray), over.or(kept).and_then(resolve))
        } else {
            let held = prev.filter(|_| snap.engaged == Some(Aim::Edge));
            match self
                .grid
                .edge_target(pt, area, SIDES, held)
                .and_then(resolve)
            {
                Some(side) => (Some(Aim::Edge), Some(side)),
                None => (None, pane_under()),
            }
        };
        snap.engaged = snap.engaged.filter(|e| aim == Some(*e));
        snap.resolved = if aim.is_none() || snap.engaged.is_some() {
            target
        } else {
            pane_under()
        };
        let waiting = aim.filter(|a| snap.engaged != Some(*a));
        snap.dwell = match (waiting, snap.dwell.take()) {
            (Some(a), Some((p, task))) if p == a => Some((p, task)),
            (Some(a), _) => Some((
                a,
                cx.spawn(async move |view, cx| {
                    cx.background_executor().timer(chrome::SNAP_DWELL).await;
                    let _ = view.update(cx, |v, cx| {
                        let Some(s) = v.snap.as_mut() else {
                            return;
                        };
                        if s.dwell.as_ref().is_some_and(|(p, _)| *p == a) {
                            s.engaged = Some(a);
                            if v.refresh_snap(cx) {
                                cx.notify();
                            }
                        }
                    });
                }),
            )),
            (None, _) => None,
        };
        let changed = snap.resolved.map(|r| r.0) != prev;
        self.snap = Some(snap);
        changed
    }

    fn track_snap(
        &mut self,
        tab: u64,
        ev: &MouseMoveEvent,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if ev.pressed_button != Some(MouseButton::Left) || !bounds.contains(&ev.position) {
            if self.snap.take().is_some() {
                cx.notify();
            }
            return;
        }
        let pointer = ev.position - bounds.origin;
        let fresh = self.snap.as_ref().is_none_or(|s| s.tab != tab);
        if fresh {
            self.snap = Some(SnapDrag {
                tab,
                bounds,
                pointer,
                resolved: None,
                engaged: None,
                dwell: None,
            });
        } else if let Some(s) = self.snap.as_mut() {
            s.bounds = bounds;
            s.pointer = pointer;
        }
        if self.refresh_snap(cx) || fresh {
            cx.notify();
        }
    }

    fn finish_snap(&mut self, ev: &MouseUpEvent, w: &mut Window, cx: &mut Context<Self>) {
        let Some(snap) = self.snap.take() else {
            return;
        };
        cx.notify();
        if !cx.has_active_drag()
            || ev.button != MouseButton::Left
            || !snap.bounds.contains(&ev.position)
        {
            return;
        }
        if let Some((_, next)) = snap.resolved {
            self.grid.set_shape(next.shape.0, next.shape.1);
            self.cells.clear();
            self.cells.extend_from_slice(next.cells());
            self.fill_empty_panes(cx);
            if !self.select_tab(snap.tab, w, cx) {
                cx.emit(TerminalPanelEvent::LayoutChanged);
            }
        }
    }

    pub(super) fn snap_host(&self, content: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let overlay = self
            .snap
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .map(|snap| {
                let preview = snap
                    .resolved
                    .and_then(|(t, a)| self.snap_preview(t, a, snap.tab));
                let tray = tray_origin(snap.coords().1)
                    .map(|_| self.snap_tray(snap.resolved.map(|r| r.0)));
                fill_layer()
                    .children(preview)
                    .children(tray)
                    .into_any_element()
            });
        let host = flex_fill().id("terminal-body").relative().flex().flex_col();
        host.debug_selector(|| "terminal-body".into())
            .on_drag_move(cx.listener(|v, e: &DragMoveEvent<PaneDrag>, _, cx| {
                v.track_snap(e.drag(cx).0, &e.event, e.bounds, cx);
            }))
            .capture_any_mouse_up(cx.listener(|v, e: &MouseUpEvent, w, cx| v.finish_snap(e, w, cx)))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, e: &MouseUpEvent, w, cx| v.finish_snap(e, w, cx)),
            )
            .child(content)
            .children(overlay)
            .into_any_element()
    }

    fn snap_preview(&self, target: DropTarget, next: Arrangement, tab: u64) -> Option<AnyElement> {
        let landing = next.pane_of(tab)?;
        let redrawn = next.shape != self.grid.shape() || matches!(target, DropTarget::Edge { .. });
        let mut layout = self.grid.clone();
        layout.set_shape(next.shape.0, next.shape.1);
        let (col_sizes, row_sizes) = (layout.col_sizes(), layout.row_sizes());
        let cols = col_sizes.len();
        let label = if redrawn {
            position_label(next.shape, landing)
        } else if self.is_shown(tab) {
            "Swap places"
        } else {
            "Show here"
        };
        let tiles = (0..cols * row_sizes.len())
            .filter(|&c| redrawn || c == landing)
            .map(|cell| {
                let (left, width) = track_span(col_sizes, cell % cols);
                let (top, height) = track_span(row_sizes, cell / cols);
                snap_tile(left, top, width, height, (cell == landing).then_some(label))
            });
        Some(
            fill_layer()
                .debug_selector(|| "snap-preview".into())
                .children(tiles)
                .into_any_element(),
        )
    }

    fn snap_tray(&self, hovered: Option<DropTarget>) -> AnyElement {
        let current = self.grid.shape();
        let footer = match hovered {
            Some(DropTarget::Layout { cols, rows, cell }) => {
                format!(
                    "{} · {}",
                    layout_label(cols, rows),
                    position_label((cols, rows), cell)
                )
            }
            _ => "Drop on a layout to snap the tab there".to_owned(),
        };
        let thumbs = div()
            .flex()
            .flex_row()
            .gap(px(chrome::SNAP_THUMB_GAP))
            .children(
                SHAPES
                    .into_iter()
                    .map(|(c, r)| snap_thumbnail(c, r, (c, r) == current, hovered)),
            );
        let c = div()
            .w(px(TRAY_W))
            .h(px(TRAY_H))
            .p(px(chrome::SNAP_TRAY_PAD))
            .flex()
            .flex_col();
        let c = c
            .gap(px(chrome::SNAP_TRAY_GAP))
            .rounded(px(chrome::SNAP_TILE_RADIUS));
        let c = c
            .border_1()
            .border_color(theme::edge_hard())
            .bg(theme::panel_lift());
        let c = c
            .font_family(chrome::CHROME_FONT)
            .text_size(px(chrome::DETAIL_TEXT_SIZE));
        let host = div()
            .absolute()
            .top(px(chrome::SNAP_TRAY_TOP))
            .left_0()
            .right_0();
        let foot = div()
            .h(px(chrome::SNAP_TRAY_FOOTER))
            .flex()
            .items_center()
            .truncate();
        let tray = c
            .debug_selector(|| "snap-tray".into())
            .text_color(theme::ash())
            .child(thumbs)
            .child(foot.child(footer));
        host.flex().justify_center().child(tray).into_any_element()
    }
}

fn snap_tile(
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    label: Option<&'static str>,
) -> AnyElement {
    let target = label.is_some();
    let (border, bg) = if target {
        (theme::focus(), theme::tint(theme::focus(), 0.2))
    } else {
        (theme::edge_hard(), theme::tint(theme::canvas(), 0.6))
    };
    let inner = div().size_full().flex().items_center().justify_center();
    let inner = inner
        .rounded(px(chrome::SNAP_TILE_RADIUS))
        .border_color(border)
        .bg(bg);
    rel_box(left, top, width, height)
        .p(px(chrome::SNAP_TILE_INSET))
        .child(
            inner
                .when(target, |t| t.border_2())
                .when(!target, |t| t.border_1())
                .when_some(label, |t, label| {
                    let pill = chrome_pill()
                        .h(px(chrome::CONTROL_HEIGHT))
                        .px(px(chrome::INSET));
                    let styled = pill.border_color(theme::focus());
                    t.child(styled.text_size(px(chrome::CONTROL_TEXT_SIZE)).child(label))
                }),
        )
        .into_any_element()
}

fn snap_thumbnail(
    cols: u8,
    rows: u8,
    current: bool,
    hovered: Option<DropTarget>,
) -> impl IntoElement {
    let (cf, rf) = (f32::from(cols), f32::from(rows));
    let frame = div()
        .relative()
        .w(px(chrome::SNAP_THUMB_WIDTH))
        .h(px(chrome::SNAP_THUMB_HEIGHT));
    frame
        .flex_shrink_0()
        .children((0..usize::from(cols) * usize::from(rows)).map(move |cell| {
            let lit = hovered == Some(DropTarget::Layout { cols, rows, cell });
            let (c, r) = (cell % usize::from(cols), cell / usize::from(cols));
            let border = if lit {
                theme::focus()
            } else if current {
                theme::ash()
            } else {
                theme::edge_hard()
            };
            let bg = if lit {
                theme::focus()
            } else {
                theme::tint(theme::bone(), 0.1)
            };
            let tile = div()
                .size_full()
                .rounded(px(2.0))
                .border_1()
                .border_color(border)
                .bg(bg);
            rel_box(c as f32 / cf, r as f32 / rf, 1.0 / cf, 1.0 / rf)
                .p(px(1.5))
                .child(tile)
        }))
}
