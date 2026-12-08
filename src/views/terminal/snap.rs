//! Drag-to-snap for tabs. While a tab is dragged over the pane area, the side of
//! the pane under the pointer opens a new row or column there, a tray offers
//! whole layouts, and a preview shows the result.
//!
//! Which way to split is read from where the pointer sits in its pane: leaning
//! to the left or right opens a column, to the top or bottom a row, and the
//! middle replaces or swaps the pane. Any pane works, not only the outer edge of
//! the area, and a tab that is already on screen can be moved this way too.
//!
//! The pane under the pointer is the default aim. A side zone and the tray only
//! take over once the pointer lingers in them, so sweeping across the area never
//! changes the layout by accident; once taken over they reach a little further,
//! so a small drift does not drop the choice. Releasing applies exactly the
//! target the preview shows.

use gpui::{
    AnyElement, Bounds, Context, DragMoveEvent, IntoElement, MouseButton, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Task, Window, div, prelude::*, px, relative,
};

use super::TerminalView;
use super::grid::{PaneDrag, layout_label, wash};
use crate::services::terminal_grid::{Arrangement, DropTarget, SHAPES, SideZones, arrange};
use crate::theme;
use crate::theme::terminal_manager as chrome;

/// How deep the zones along the sides of a pane reach.
const SIDES: SideZones = SideZones {
    fraction: chrome::SNAP_SIDE_FRACTION,
    min: chrome::SNAP_SIDE_MIN,
    max: chrome::SNAP_SIDE_MAX,
    hold: chrome::SNAP_HOLD,
};

/// Border of the layout tray.
const TRAY_BORDER: f32 = 1.0;
/// Room kept beside the tray so it never touches the sides of a narrow pane area.
const TRAY_MARGIN: f32 = 16.0;
/// Pane area that must stay below the tray so the preview remains readable.
const TRAY_CLEARANCE: f32 = 120.0;

/// A zone the pointer can be deliberately aiming at, as opposed to passing over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Aim {
    /// A side zone of a pane, which opens a row or column there.
    Edge,
    /// The layout tray.
    Tray,
}

/// What lies under the pointer, before it is known whether the pointer means it.
struct Probe {
    /// The zone the pointer is in, if it is in one that must be aimed at.
    aim: Option<Aim>,
    /// What a release would do if the pointer does mean this spot.
    target: Option<DropTarget>,
}

/// A tab being dragged over the pane area, and what releasing it here would do.
pub(super) struct SnapDrag {
    tab: u64,
    bounds: Bounds<Pixels>,
    /// The pointer, relative to the pane area.
    pointer: Point<Pixels>,
    /// What a release does now. Exactly what the preview shows.
    target: Option<DropTarget>,
    /// The zone the pointer has lingered in. Moves inside it take effect at once.
    engaged: Option<Aim>,
    /// Engages the zone the pointer is in once it has stayed there long enough.
    /// Dropping the task cancels it, so leaving the zone needs no bookkeeping.
    dwell: Option<(Aim, Task<()>)>,
}

impl SnapDrag {
    fn point(&self) -> (f32, f32) {
        (f32::from(self.pointer.x), f32::from(self.pointer.y))
    }

    fn area(&self) -> (f32, f32) {
        (
            f32::from(self.bounds.size.width),
            f32::from(self.bounds.size.height),
        )
    }
}

/// The layout tray's box inside a pane area, in logical pixels.
struct Tray {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

/// Width and height of the tray: a row of thumbnails above a caption.
fn tray_size() -> (f32, f32) {
    let count = SHAPES.len() as f32;
    let inset = TRAY_BORDER + chrome::SNAP_TRAY_PAD;
    let width =
        count * chrome::SNAP_THUMB_WIDTH + (count - 1.0) * chrome::SNAP_THUMB_GAP + 2.0 * inset;
    let height =
        chrome::SNAP_THUMB_HEIGHT + chrome::SNAP_TRAY_GAP + chrome::SNAP_TRAY_FOOTER + 2.0 * inset;
    (width, height)
}

/// The tray for a pane area of `area` pixels, hidden when the area is too small for it.
fn tray(area: (f32, f32)) -> Option<Tray> {
    let (width, height) = tray_size();
    let fits = area.0 >= width + 2.0 * TRAY_MARGIN
        && area.1 >= chrome::SNAP_TRAY_TOP + height + TRAY_CLEARANCE;
    fits.then(|| Tray {
        x: (area.0 - width) / 2.0,
        y: chrome::SNAP_TRAY_TOP,
        width,
        height,
    })
}

/// What the pointer is over in the tray: `None` outside it, `Some(None)` on its
/// padding, and the layout cell under it otherwise. `reach` widens the tray on
/// every side; the extra margin counts as padding.
fn tray_hit(point: (f32, f32), area: (f32, f32), reach: f32) -> Option<Option<DropTarget>> {
    let tray = tray(area)?;
    let (x, y) = (point.0 - tray.x, point.1 - tray.y);
    if x < -reach || y < -reach || x >= tray.width + reach || y >= tray.height + reach {
        return None;
    }
    let inset = TRAY_BORDER + chrome::SNAP_TRAY_PAD;
    let cell = SHAPES
        .iter()
        .enumerate()
        .find_map(|(index, &(cols, rows))| {
            let left = inset + index as f32 * (chrome::SNAP_THUMB_WIDTH + chrome::SNAP_THUMB_GAP);
            let (across, down) = (x - left, y - inset);
            let inside = (0.0..chrome::SNAP_THUMB_WIDTH).contains(&across)
                && (0.0..chrome::SNAP_THUMB_HEIGHT).contains(&down);
            inside.then(|| {
                let col = (across / chrome::SNAP_THUMB_WIDTH * f32::from(cols)) as usize;
                let row = (down / chrome::SNAP_THUMB_HEIGHT * f32::from(rows)) as usize;
                DropTarget::Layout {
                    cols,
                    rows,
                    cell: row.min(usize::from(rows) - 1) * usize::from(cols)
                        + col.min(usize::from(cols) - 1),
                }
            })
        });
    Some(cell)
}

/// Where `cell` sits in a `shape` layout, in words.
fn position_label(shape: (u8, u8), cell: usize) -> &'static str {
    match (shape, cell) {
        ((1, 1), _) => "Whole area",
        ((2, 1), 0) => "Left half",
        ((2, 1), _) => "Right half",
        ((1, 2), 0) => "Top half",
        ((1, 2), _) => "Bottom half",
        ((3, 1), 0) => "Left third",
        ((3, 1), 1) => "Middle third",
        ((3, 1), _) => "Right third",
        ((1, 3), 0) => "Top third",
        ((1, 3), 1) => "Middle third",
        ((1, 3), _) => "Bottom third",
        ((2, 2), 0) => "Top left",
        ((2, 2), 1) => "Top right",
        ((2, 2), 2) => "Bottom left",
        ((2, 2), _) => "Bottom right",
        _ => "Pane",
    }
}

/// Start and length of track `index` as fractions of its axis.
fn span(fractions: &[f32], index: usize) -> (f32, f32) {
    let start = fractions.iter().take(index).sum();
    (start, fractions.get(index).copied().unwrap_or_default())
}

impl TerminalView {
    fn arrangement(&self, target: DropTarget, tab: u64) -> Option<Arrangement> {
        arrange(target, self.grid.shape(), &self.cells, tab, &self.tab_ids())
    }

    /// Show `tab` as `target` describes: reshape the grid, move the tab in, and
    /// open a terminal in any pane that is left empty, as the layout menu does.
    pub(super) fn apply_drop(
        &mut self,
        tab: u64,
        target: DropTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(next) = self.arrangement(target, tab) else {
            return;
        };
        self.grid.set_shape(next.shape.0, next.shape.1);
        self.cells = next.cells;
        self.fill_empty_panes(cx);
        self.select_tab(tab, window, cx);
    }

    /// Dropping on the pane at `point`, if that would change anything.
    fn pane_under(&self, point: (f32, f32), area: (f32, f32), tab: u64) -> Option<DropTarget> {
        let target = DropTarget::Pane(self.grid.cell_at(point.0 / area.0, point.1 / area.1));
        self.arrangement(target, tab).is_some().then_some(target)
    }

    /// What lies under the pointer, and whether it is in a zone that must be aimed at.
    fn probe(&self, snap: &SnapDrag) -> Probe {
        let (point, area) = (snap.point(), snap.area());
        let valid = |target: DropTarget| {
            self.arrangement(target, snap.tab)
                .is_some()
                .then_some(target)
        };
        // The tray the pointer already lingered in keeps a little extra reach.
        let tray_reach = if snap.engaged == Some(Aim::Tray) {
            chrome::SNAP_HOLD
        } else {
            0.0
        };
        if let Some(over) = tray_hit(point, area, tray_reach) {
            // Crossing the gap between two thumbnails keeps the layout last aimed at.
            let kept = snap.target.filter(|target| {
                snap.engaged == Some(Aim::Tray) && matches!(target, DropTarget::Layout { .. })
            });
            return Probe {
                aim: Some(Aim::Tray),
                target: over.or(kept).and_then(valid),
            };
        }
        // A side only counts when the layout can take a row or column there;
        // otherwise the pane is simply the target, as in a full 2 × 2 grid.
        let held = snap.target.filter(|_| snap.engaged == Some(Aim::Edge));
        let side = self.grid.edge_target(point, area, SIDES, held);
        if let Some(side) = side.and_then(valid) {
            return Probe {
                aim: Some(Aim::Edge),
                target: Some(side),
            };
        }
        Probe {
            aim: None,
            target: self.pane_under(point, area, snap.tab),
        }
    }

    /// Work out what a release would do from where the pointer is, and start or
    /// cancel the timer that lets a side zone or the tray take over. Reports
    /// whether the target changed.
    fn refresh_snap(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mut snap) = self.snap.take() else {
            return false;
        };
        let probe = self.probe(&snap);
        // Leaving a zone ends its hold; aiming goes back to the pane underneath.
        snap.engaged = snap.engaged.filter(|aim| probe.aim == Some(*aim));
        let previous = snap.target;
        snap.target = if probe.aim.is_none() || snap.engaged.is_some() {
            probe.target
        } else {
            // The pointer is only passing through: stay on the pane below until it lingers.
            self.pane_under(snap.point(), snap.area(), snap.tab)
        };
        let waiting = probe.aim.filter(|aim| snap.engaged != Some(*aim));
        snap.dwell = match (waiting, snap.dwell.take()) {
            (Some(aim), Some((pending, task))) if pending == aim => Some((pending, task)),
            (Some(aim), _) => Some((aim, Self::dwell_timer(aim, cx))),
            (None, _) => None,
        };
        let changed = snap.target != previous;
        self.snap = Some(snap);
        changed
    }

    fn dwell_timer(aim: Aim, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(chrome::SNAP_DWELL).await;
            let _ = view.update(cx, |view, cx| view.engage_snap(aim, cx));
        })
    }

    /// The pointer stayed in `aim`'s zone long enough: take its target.
    fn engage_snap(&mut self, aim: Aim, cx: &mut Context<Self>) {
        let Some(snap) = self.snap.as_mut() else {
            return;
        };
        if !snap
            .dwell
            .as_ref()
            .is_some_and(|(pending, _)| *pending == aim)
        {
            return;
        }
        snap.engaged = Some(aim);
        if self.refresh_snap(cx) {
            cx.notify();
        }
    }

    fn track_snap(
        &mut self,
        tab: u64,
        event: &MouseMoveEvent,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // A release outside the window never arrives; the next move without the button ends the drag.
        if event.pressed_button != Some(MouseButton::Left) || !bounds.contains(&event.position) {
            self.clear_snap(cx);
            return;
        }
        let pointer = event.position - bounds.origin;
        let fresh = self.snap.as_ref().is_none_or(|snap| snap.tab != tab);
        if fresh {
            self.snap = Some(SnapDrag {
                tab,
                bounds,
                pointer,
                target: None,
                engaged: None,
                dwell: None,
            });
        } else if let Some(snap) = self.snap.as_mut() {
            snap.bounds = bounds;
            snap.pointer = pointer;
        }
        if self.refresh_snap(cx) || fresh {
            cx.notify();
        }
    }

    fn clear_snap(&mut self, cx: &mut Context<Self>) {
        if self.snap.take().is_some() {
            cx.notify();
        }
    }

    fn finish_snap(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snap) = self.snap.take() else {
            return;
        };
        cx.notify();
        // Without a live drag this is an ordinary click, and the state is left over.
        if !cx.has_active_drag()
            || event.button != MouseButton::Left
            || !snap.bounds.contains(&event.position)
        {
            return;
        }
        // The preview was the promise: apply what it showed, not a fresh guess.
        if let Some(target) = snap.target {
            self.apply_drop(snap.tab, target, window, cx);
        }
    }

    /// Wrap the panes (or the single tab) in the area that receives snap drags.
    pub(super) fn snap_host(&self, content: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("terminal-body")
            .debug_selector(|| "terminal-body".into())
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(|view, event: &DragMoveEvent<PaneDrag>, _, cx| {
                let tab = event.drag(cx).tab;
                view.track_snap(tab, &event.event, event.bounds, cx);
            }))
            // Capture phase, so a terminal underneath cannot swallow the release.
            .capture_any_mouse_up(cx.listener(|view, event: &MouseUpEvent, window, cx| {
                view.finish_snap(event, window, cx)
            }))
            // A divider occludes the area beneath it, so a release on one counts as outside.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, window, cx| {
                    view.finish_snap(event, window, cx)
                }),
            )
            .child(content)
            .children(self.snap_overlay(cx))
            .into_any_element()
    }

    fn snap_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let snap = self.snap.as_ref().filter(|_| cx.has_active_drag())?;
        let area = (
            f32::from(snap.bounds.size.width),
            f32::from(snap.bounds.size.height),
        );
        let preview = snap
            .target
            .and_then(|target| self.snap_preview(target, snap.tab));
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .children(preview)
                .children(tray(area).map(|_| self.snap_tray(snap.target)))
                .into_any_element(),
        )
    }

    /// The layout the release would produce, with the tab's pane highlighted.
    fn snap_preview(&self, target: DropTarget, tab: u64) -> Option<AnyElement> {
        let next = self.arrangement(target, tab)?;
        let landing = next.pane_of(tab)?;
        let reshaped = next.shape != self.grid.shape();
        // A row or column drop redraws the layout even when its shape stays the same.
        let redrawn = reshaped || matches!(target, DropTarget::Edge { .. });
        let mut layout = self.grid.clone();
        layout.set_shape(next.shape.0, next.shape.1);
        let columns = layout.column_fractions();
        let rows = layout.row_fractions();
        let label = if redrawn {
            position_label(next.shape, landing)
        } else if self.is_shown(tab) {
            "Swap places"
        } else {
            "Show here"
        };
        // Moving within the layout highlights one pane; a new layout outlines them all.
        let tiles = (0..columns.len() * rows.len())
            .filter(|cell| redrawn || *cell == landing)
            .map(|cell| {
                let (left, width) = span(&columns, cell % columns.len());
                let (top, height) = span(&rows, cell / columns.len());
                let target = cell == landing;
                snap_tile(left, top, width, height, target.then_some(label))
            });
        Some(
            div()
                .debug_selector(|| "snap-preview".into())
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .children(tiles)
                .into_any_element(),
        )
    }

    fn snap_tray(&self, hovered: Option<DropTarget>) -> AnyElement {
        let current = self.grid.shape();
        let (width, height) = tray_size();
        let footer = match hovered {
            Some(DropTarget::Layout { cols, rows, cell }) => format!(
                "{} · {}",
                layout_label(cols, rows),
                position_label((cols, rows), cell)
            ),
            Some(DropTarget::Pane(_) | DropTarget::Edge { .. }) | None => {
                "Drop on a layout to snap the tab there".to_owned()
            }
        };
        div()
            .absolute()
            .top(px(chrome::SNAP_TRAY_TOP))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "snap-tray".into())
                    .w(px(width))
                    .h(px(height))
                    .p(px(chrome::SNAP_TRAY_PAD))
                    .flex()
                    .flex_col()
                    .gap(px(chrome::SNAP_TRAY_GAP))
                    .rounded(px(chrome::SNAP_TILE_RADIUS))
                    .border_1()
                    .border_color(theme::edge_hard())
                    .bg(theme::panel_lift())
                    .font_family(chrome::CHROME_FONT)
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .text_color(theme::ash())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(chrome::SNAP_THUMB_GAP))
                            .children(SHAPES.into_iter().map(|(cols, rows)| {
                                snap_thumbnail(cols, rows, (cols, rows) == current, hovered)
                            })),
                    )
                    .child(
                        div()
                            .h(px(chrome::SNAP_TRAY_FOOTER))
                            .flex()
                            .items_center()
                            .truncate()
                            .child(footer),
                    ),
            )
            .into_any_element()
    }
}

/// One pane of the previewed layout; the target is filled and named.
fn snap_tile(
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    label: Option<&'static str>,
) -> AnyElement {
    let target = label.is_some();
    div()
        .absolute()
        .left(relative(left))
        .top(relative(top))
        .w(relative(width))
        .h(relative(height))
        .p(px(chrome::SNAP_TILE_INSET))
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(chrome::SNAP_TILE_RADIUS))
                .when(target, |tile| {
                    tile.border_2()
                        .border_color(theme::focus())
                        .bg(wash(theme::focus(), 0.2))
                })
                .when(!target, |tile| {
                    tile.border_1()
                        .border_color(theme::edge_hard())
                        .bg(wash(theme::canvas(), 0.6))
                })
                .children(label.map(|label| {
                    div()
                        .h(px(chrome::CONTROL_HEIGHT))
                        .px(px(chrome::INSET))
                        .flex()
                        .items_center()
                        .rounded(px(chrome::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme::focus())
                        .bg(theme::panel_lift())
                        .font_family(chrome::CHROME_FONT)
                        .text_size(px(chrome::CONTROL_TEXT_SIZE))
                        .text_color(theme::bone())
                        .child(label)
                })),
        )
        .into_any_element()
}

/// A tray entry: a miniature of one layout whose panes are each a drop target.
fn snap_thumbnail(
    cols: u8,
    rows: u8,
    current: bool,
    hovered: Option<DropTarget>,
) -> impl IntoElement {
    div()
        .relative()
        .w(px(chrome::SNAP_THUMB_WIDTH))
        .h(px(chrome::SNAP_THUMB_HEIGHT))
        .flex_shrink_0()
        .children((0..usize::from(cols) * usize::from(rows)).map(move |cell| {
            let lit = hovered == Some(DropTarget::Layout { cols, rows, cell });
            let (col, row) = (cell % usize::from(cols), cell / usize::from(cols));
            div()
                .absolute()
                .left(relative(col as f32 / f32::from(cols)))
                .top(relative(row as f32 / f32::from(rows)))
                .w(relative(1.0 / f32::from(cols)))
                .h(relative(1.0 / f32::from(rows)))
                .p(px(1.5))
                .child(
                    div()
                        .size_full()
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(if lit {
                            theme::focus()
                        } else if current {
                            theme::ash()
                        } else {
                            theme::edge_hard()
                        })
                        .bg(if lit {
                            theme::focus()
                        } else {
                            wash(theme::bone(), 0.1)
                        }),
                )
        }))
}
