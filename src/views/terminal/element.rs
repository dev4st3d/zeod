use std::sync::Arc;

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, Element, ElementId, ElementInputHandler, Entity,
    FontStyle, FontWeight, GlobalElementId, HighlightStyle, InspectorElementId, IntoElement,
    LayoutId, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Rgba, ShapedLine,
    StrikethroughStyle, Style, TextRun, TextStyle, UnderlineStyle, Window, fill, point, px,
    relative, size,
};

use super::TerminalSession;
use crate::services::terminal::TerminalSize;
use crate::services::terminal_engine::{
    TerminalColor, TerminalCursorShape, cell_flags, xterm_color,
};
use crate::services::terminal_font::TerminalFont;
use crate::theme;

pub(super) struct TerminalElement {
    pub(super) session: Entity<TerminalSession>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TerminalGeometry {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) cell_width: Pixels,
    pub(super) cell_height: Pixels,
    pub(super) cursor_bounds: Bounds<Pixels>,
}

impl TerminalGeometry {
    pub(super) fn cell_at(
        &self,
        position: Point<Pixels>,
        terminal_size: TerminalSize,
    ) -> (usize, usize, bool) {
        let x = (position.x - self.bounds.left()) / self.cell_width;
        let y = (position.y - self.bounds.top()) / self.cell_height;
        let col = (x.floor() as isize)
            .clamp(0, isize::try_from(terminal_size.cols - 1).unwrap_or(0))
            as usize;
        let row = (y.floor() as isize)
            .clamp(0, isize::try_from(terminal_size.rows - 1).unwrap_or(0))
            as usize;
        let right_half = x >= f32::from(terminal_size.cols) || (x > 0.0 && x.fract() >= 0.5);
        (row, col, right_half)
    }

    fn terminal_size(&self) -> TerminalSize {
        TerminalSize::new(
            (self.bounds.size.height / self.cell_height)
                .floor()
                .max(1.0) as u16,
            (self.bounds.size.width / self.cell_width).floor().max(2.0) as u16,
        )
    }

    /// True when the grid dimensions changed (ignoring cursor movement).
    fn same_grid_layout(&self, other: &Self) -> bool {
        self.bounds.size == other.bounds.size
            && self.cell_width == other.cell_width
            && self.cell_height == other.cell_height
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FontMetricsKey {
    family: gpui::SharedString,
    size_bits: u32,
    line_height_bits: u32,
    rem_bits: u32,
}

#[derive(Clone, Copy)]
struct BgSpan {
    start_col: usize,
    len_cols: usize,
    color: Rgba,
}

struct ShapedSegment {
    start_col: usize,
    line: ShapedLine,
    baseline_adjust: Pixels,
}

#[derive(Clone)]
struct CachedRow {
    hash: u64,
    backgrounds: Arc<[BgSpan]>,
    segments: Arc<[ShapedSegment]>,
}

impl CachedRow {
    fn empty() -> Self {
        Self {
            hash: 0,
            backgrounds: Arc::from([]),
            segments: Arc::from([]),
        }
    }
}

/// Per-session cache for font metrics and shaped visible rows.
/// Unchanged rows skip shaping and background merging completely.
#[derive(Default)]
pub(super) struct TerminalRenderCache {
    font_key: Option<FontMetricsKey>,
    appearance: Option<theme::Appearance>,
    cell_width: Pixels,
    cell_height: Pixels,
    baseline: Pixels,
    rows: Vec<CachedRow>,
}

impl TerminalRenderCache {
    pub(super) fn invalidate(&mut self) {
        self.rows.clear();
        self.appearance = None;
    }
}

struct PaintedRow {
    row: usize,
    backgrounds: Arc<[BgSpan]>,
    segments: Arc<[ShapedSegment]>,
}

pub(super) struct PrepaintState {
    geometry: TerminalGeometry,
    rows: Vec<PaintedRow>,
    cursor: Vec<PaintQuad>,
    composition: Option<(Point<Pixels>, ShapedLine)>,
    cursor_blinking: bool,
}

impl IntoElement for TerminalElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some("terminal-grid".into())
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PrepaintState {
        let font = TerminalFont::global(cx);
        let font_family = font.family.clone();
        let row_height = font.line_height_px();
        let rem_size = window.rem_size();
        let font_size = theme::text_size(font.size).to_pixels(rem_size);
        let appearance = theme::appearance();
        let font_key = FontMetricsKey {
            family: font_family.clone(),
            size_bits: font.size.to_bits(),
            line_height_bits: font.line_height.to_bits(),
            rem_bits: f32::from(rem_size).to_bits(),
        };
        let default_style = TextStyle {
            font_family,
            font_size: font_size.into(),
            ..TextStyle::default()
        };

        let (
            cell_width,
            cell_height,
            baseline,
            cursor_info,
            visible_rows,
            rows_out,
            composition,
            focused,
            cursor_visible,
            block_in_selection,
        ) = self.session.update(cx, |session, _| {
            let cache = &mut session.render_cache;
            if cache.font_key.as_ref() != Some(&font_key) {
                let metrics = window.text_system().shape_line(
                    "M".into(),
                    font_size,
                    &[default_style.to_run(1)],
                    None,
                );
                // Whole-pixel advance avoids hairline seams between adjacent background runs.
                cache.cell_width = metrics.width.round().max(px(1.0));
                cache.cell_height = px(row_height).max(metrics.ascent + metrics.descent).ceil();
                cache.baseline = (cache.cell_height + metrics.ascent - metrics.descent) / 2.0;
                cache.font_key = Some(font_key);
                cache.rows.clear();
            }
            if cache.appearance != Some(appearance) {
                cache.appearance = Some(appearance);
                cache.rows.clear();
            }

            let cell_width = cache.cell_width;
            let cell_height = cache.cell_height;
            let baseline = cache.baseline;

            let (engine_rows, engine_cols) = session.engine.visible_dims();
            let max_rows = (f32::from(bounds.size.height) / f32::from(cell_height))
                .ceil()
                .max(0.0) as usize;
            let max_cols = (f32::from(bounds.size.width) / f32::from(cell_width))
                .ceil()
                .max(0.0) as usize;
            let visible_rows = engine_rows.min(max_rows);
            let visible_cols = engine_cols.min(max_cols);

            let cursor_info = session.engine.cursor_info();
            let focused = session.focus_handle.is_focused(window);
            let cursor_visible = !cursor_info.blinking || session.cursor_visible;
            let block_cursor =
                if focused && cursor_visible && cursor_info.shape == TerminalCursorShape::Block {
                    cursor_info.cell
                } else {
                    None
                };
            let hovered_link = session
                .ctrl_held
                .then_some(session.hovered_link.as_ref())
                .flatten();

            cache.rows.resize_with(visible_rows, CachedRow::empty);
            let mut rows_out = Vec::with_capacity(visible_rows);
            let mut block_in_selection = false;

            for row in 0..visible_rows {
                let block_col = block_cursor.and_then(|(r, c)| (r == row).then_some(c));
                let hover_cols =
                    hovered_link.and_then(|link| (link.row == row).then_some(&link.cols));
                let row_hash = session
                    .engine
                    .row_hash(row, visible_cols, block_col, hover_cols)
                    ^ 1; // ensure non-zero hash distinguishes from empty sentinel

                if cache.rows[row].hash != row_hash {
                    let (backgrounds, segments, cursor_selected) = shape_terminal_row(
                        &session.engine,
                        row,
                        visible_cols,
                        block_col,
                        hover_cols,
                        &default_style,
                        font_size,
                        cell_width,
                        cell_height,
                        baseline,
                        window,
                    );
                    if cursor_selected {
                        block_in_selection = true;
                    }
                    cache.rows[row] = CachedRow {
                        hash: row_hash,
                        backgrounds,
                        segments,
                    };
                } else if let Some(col) = block_col {
                    // Quick check for block cursor inside a selected cell when row hit cache.
                    session
                        .engine
                        .for_each_row_cell(row, col + 1, |c, _, _, _, _, _, sel| {
                            if c == col && sel {
                                block_in_selection = true;
                            }
                        });
                }

                let cached = &cache.rows[row];
                if !cached.backgrounds.is_empty() || !cached.segments.is_empty() {
                    rows_out.push(PaintedRow {
                        row,
                        backgrounds: Arc::clone(&cached.backgrounds),
                        segments: Arc::clone(&cached.segments),
                    });
                }
            }

            let composition = if focused && !session.composition.is_empty() {
                let text = session.composition.replace(['\n', '\r'], " ");
                let style = default_style.clone().highlight(HighlightStyle {
                    color: Some(theme::bone().into()),
                    background_color: Some(theme::panel_lift().into()),
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(theme::focus().into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
                let shaped = window.text_system().shape_line(
                    text.clone().into(),
                    font_size,
                    &[style.to_run(text.len())],
                    None,
                );
                let cursor_cell = cursor_info.cell.unwrap_or((0, 0));
                let max_x = (bounds.right() - shaped.width).max(bounds.left());
                let x = (bounds.left() + cell_width * cursor_cell.1).min(max_x);
                let line_baseline = (cell_height + shaped.ascent - shaped.descent) / 2.0;
                let y = bounds.top() + cell_height * cursor_cell.0 + (baseline - line_baseline);
                Some((point(x, y), shaped))
            } else {
                None
            };

            (
                cell_width,
                cell_height,
                baseline,
                cursor_info,
                visible_rows,
                rows_out,
                composition,
                focused,
                cursor_visible,
                block_in_selection,
            )
        });

        let _ = (baseline, visible_rows);
        let cursor_cell = cursor_info.cell.unwrap_or((0, 0));
        let cursor_width = if cursor_info.wide {
            cell_width * 2.0
        } else {
            cell_width
        };
        let cursor_bounds = Bounds::new(
            point(
                bounds.left() + cell_width * cursor_cell.1,
                bounds.top() + cell_height * cursor_cell.0,
            ),
            size(cursor_width, cell_height),
        );
        let geometry = TerminalGeometry {
            bounds,
            cell_width,
            cell_height,
            cursor_bounds,
        };

        let mut cursor = Vec::new();
        if cursor_info.cell.is_some() && (!focused || cursor_visible) {
            if focused {
                match cursor_info.shape {
                    TerminalCursorShape::Block if block_in_selection => {
                        push_cursor_outline(&mut cursor, cursor_bounds, theme::focus());
                    }
                    TerminalCursorShape::Block => {}
                    TerminalCursorShape::Beam => cursor.push(fill(
                        Bounds::new(cursor_bounds.origin, size(px(2.0), cell_height)),
                        theme::focus(),
                    )),
                    TerminalCursorShape::Underline => cursor.push(fill(
                        Bounds::new(
                            point(cursor_bounds.left(), cursor_bounds.bottom() - px(2.0)),
                            size(cursor_width, px(2.0)),
                        ),
                        theme::focus(),
                    )),
                }
            } else {
                push_cursor_outline(&mut cursor, cursor_bounds, theme::ash());
            }
        }

        PrepaintState {
            geometry,
            rows: rows_out,
            cursor,
            composition,
            cursor_blinking: cursor_info.blinking,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.session.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.session.clone()),
            cx,
        );
        let cell_width = prepaint.geometry.cell_width;
        let cell_height = prepaint.geometry.cell_height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // Paint merged non-default cell background runs first.
            for painted in &prepaint.rows {
                let y = bounds.top() + cell_height * painted.row;
                for span in painted.backgrounds.iter() {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() + cell_width * span.start_col, y),
                            size(cell_width * span.len_cols, cell_height),
                        ),
                        span.color,
                    ));
                }
            }
            for painted in &prepaint.rows {
                let y = bounds.top() + cell_height * painted.row;
                for segment in painted.segments.iter() {
                    let _ = segment.line.paint(
                        point(
                            bounds.left() + cell_width * segment.start_col,
                            y + segment.baseline_adjust,
                        ),
                        cell_height,
                        window,
                        cx,
                    );
                }
            }
            for cursor in prepaint.cursor.drain(..) {
                window.paint_quad(cursor);
            }
            if let Some((origin, line)) = &prepaint.composition {
                let _ = line.paint_background(*origin, cell_height, window, cx);
                let _ = line.paint(*origin, cell_height, window, cx);
            }
        });

        let geometry = prepaint.geometry;
        let (state_changed, layout_changed) = {
            let session = self.session.read(cx);
            let prev = session.geometry;
            let state_changed =
                prev != Some(geometry) || session.cursor_blinking != prepaint.cursor_blinking;
            let layout_changed = prev.is_none_or(|prev| !prev.same_grid_layout(&geometry));
            (state_changed, layout_changed)
        };
        if state_changed {
            let blinking_changed = self.session.update(cx, |session, _| {
                let was_blinking = session.cursor_blinking;
                session.geometry = Some(geometry);
                session.cursor_blinking = prepaint.cursor_blinking;
                was_blinking != session.cursor_blinking
            });
            if blinking_changed {
                let session = self.session.downgrade();
                cx.defer(move |cx| {
                    let _ = session.update(cx, |session, cx| session.sync_cursor_blink(cx));
                });
            }
        }
        if layout_changed {
            let session = self.session.downgrade();
            cx.defer(move |cx| {
                let _ = session.update(cx, |session, cx| {
                    // An old frame must never resize a newly selected layout.
                    if session
                        .geometry
                        .is_none_or(|g| !g.same_grid_layout(&geometry))
                    {
                        return;
                    }
                    session.engine.set_cell_size(
                        f32::from(geometry.cell_width).round().max(1.0) as u16,
                        f32::from(geometry.cell_height).round().max(1.0) as u16,
                    );
                    session.resize(geometry.terminal_size(), cx);
                });
            });
        }
        let session = self.session.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let view = session.read(cx);
            if bounds.contains(&event.position) || view.selecting || view.pressed_button.is_some() {
                session.update(cx, |session, cx| session.on_mouse_move(event, window, cx));
            }
        });
        let session = self.session.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let view = session.read(cx);
            if view.selecting || view.pressed_button.is_some() {
                session.update(cx, |session, cx| session.on_mouse_up(event, window, cx));
            }
        });
    }
}

fn push_cursor_outline(quads: &mut Vec<PaintQuad>, bounds: Bounds<Pixels>, color: Rgba) {
    let w = bounds.size.width;
    let h = bounds.size.height;
    for border in [
        Bounds::new(bounds.origin, size(w, px(1.0))),
        Bounds::new(
            point(bounds.left(), bounds.bottom() - px(1.0)),
            size(w, px(1.0)),
        ),
        Bounds::new(bounds.origin, size(px(1.0), h)),
        Bounds::new(
            point(bounds.right() - px(1.0), bounds.top()),
            size(px(1.0), h),
        ),
    ] {
        quads.push(fill(border, color));
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RunStyleKey {
    fg: Rgba,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    link_hover: bool,
}

impl RunStyleKey {
    fn to_run(self, default_style: &TextStyle, len: usize) -> TextRun {
        let style = default_style.clone().highlight(HighlightStyle {
            color: Some(self.fg.into()),
            font_weight: self.bold.then_some(FontWeight::BOLD),
            font_style: self.italic.then_some(FontStyle::Italic),
            underline: (self.underline || self.link_hover).then_some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(if self.link_hover {
                    theme::focus().into()
                } else {
                    self.fg.into()
                }),
                ..Default::default()
            }),
            strikethrough: self.strikethrough.then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(self.fg.into()),
            }),
            ..Default::default()
        });
        style.to_run(len)
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_terminal_row(
    engine: &crate::services::terminal_engine::TerminalEngine,
    row: usize,
    max_cols: usize,
    block_cursor_col: Option<usize>,
    hover_cols: Option<&std::ops::Range<usize>>,
    default_style: &TextStyle,
    font_size: Pixels,
    cell_width: Pixels,
    cell_height: Pixels,
    baseline: Pixels,
    window: &mut Window,
) -> (Arc<[BgSpan]>, Arc<[ShapedSegment]>, bool) {
    let default_bg = theme::canvas();
    let mut backgrounds: Vec<BgSpan> = Vec::new();
    let mut segments: Vec<ShapedSegment> = Vec::new();
    let mut block_in_selection = false;

    // Coalesced ASCII monospace run state.
    let mut ascii_start_col: usize = 0;
    let mut ascii_text = String::new();
    let mut ascii_runs: Vec<(RunStyleKey, usize)> = Vec::new();
    let mut pending_spaces: usize = 0;

    let flush_ascii = |segments: &mut Vec<ShapedSegment>,
                       ascii_start_col: usize,
                       ascii_text: &mut String,
                       ascii_runs: &mut Vec<(RunStyleKey, usize)>,
                       pending_spaces: &mut usize,
                       window: &mut Window| {
        *pending_spaces = 0;
        if ascii_text.is_empty() {
            ascii_runs.clear();
            return;
        }
        let runs: Vec<TextRun> = ascii_runs
            .drain(..)
            .map(|(key, len)| key.to_run(default_style, len))
            .collect();
        let text = std::mem::take(ascii_text);
        let shaped =
            window
                .text_system()
                .shape_line(text.into(), font_size, &runs, Some(cell_width));
        segments.push(ShapedSegment {
            start_col: ascii_start_col,
            line: shaped,
            baseline_adjust: px(0.0),
        });
    };

    engine.for_each_row_cell(
        row,
        max_cols,
        |col, ch, zw, fg_raw, bg_raw, flags, selected| {
            let wide = (flags & cell_flags::WIDE) != 0;
            let wide_spacer = (flags & cell_flags::WIDE_SPACER) != 0;
            let underline = (flags & cell_flags::UNDERLINE) != 0;
            let strikethrough = (flags & cell_flags::STRIKETHROUGH) != 0;
            let bold = (flags & cell_flags::BOLD) != 0;
            let italic = (flags & cell_flags::ITALIC) != 0;
            let dim = (flags & cell_flags::DIM) != 0;
            let inverse = (flags & cell_flags::INVERSE) != 0;

            let link_hover = hover_cols.is_some_and(|cols| cols.contains(&col));
            let (mut foreground, mut background) =
                cell_colors(fg_raw, bg_raw, dim, inverse, selected);
            if link_hover && !selected {
                foreground = theme::focus();
            }
            let at_cursor = block_cursor_col == Some(col)
                || (wide_spacer && col > 0 && block_cursor_col == Some(col - 1));
            if at_cursor {
                if selected {
                    // Keep block cursor legible inside a selection.
                    block_in_selection = true;
                    foreground = theme::focus();
                    background = theme::canvas();
                } else {
                    foreground = theme::canvas();
                    background = theme::focus();
                }
            }

            // Merge consecutive non-default background cells horizontally.
            if background != default_bg {
                if let Some(last) = backgrounds.last_mut()
                    && last.start_col + last.len_cols == col
                    && last.color == background
                {
                    last.len_cols += 1;
                } else {
                    backgrounds.push(BgSpan {
                        start_col: col,
                        len_cols: 1,
                        color: background,
                    });
                }
            }

            let plain_space =
                ch == ' ' && zw.is_empty() && !underline && !strikethrough && !link_hover;
            if wide_spacer || plain_space {
                if !ascii_text.is_empty() {
                    if !wide_spacer && pending_spaces < 8 {
                        pending_spaces += 1;
                    } else {
                        flush_ascii(
                            &mut segments,
                            ascii_start_col,
                            &mut ascii_text,
                            &mut ascii_runs,
                            &mut pending_spaces,
                            window,
                        );
                    }
                }
                return;
            }

            let style_key = RunStyleKey {
                fg: foreground,
                bold,
                italic,
                underline,
                strikethrough,
                link_hover,
            };

            // Fast path: printable ASCII without combining marks coalesces into one row segment.
            if !wide && zw.is_empty() && ch.is_ascii() && (' '..='~').contains(&ch) {
                if ascii_text.is_empty() {
                    ascii_start_col = col;
                    pending_spaces = 0;
                } else if pending_spaces > 0 {
                    // Materialize the short interior space gap inside the same shaped segment.
                    for _ in 0..pending_spaces {
                        ascii_text.push(' ');
                    }
                    let space_style = RunStyleKey {
                        fg: foreground,
                        bold: false,
                        italic: false,
                        underline: false,
                        strikethrough: false,
                        link_hover: false,
                    };
                    if let Some((last_key, last_len)) = ascii_runs.last_mut()
                        && *last_key == space_style
                    {
                        *last_len += pending_spaces;
                    } else {
                        ascii_runs.push((space_style, pending_spaces));
                    }
                    pending_spaces = 0;
                }
                ascii_text.push(ch);
                if let Some((last_key, last_len)) = ascii_runs.last_mut()
                    && *last_key == style_key
                {
                    *last_len += 1;
                } else {
                    ascii_runs.push((style_key, 1));
                }
                return;
            }

            // Complex / non-ASCII / wide / combining cluster: flush ASCII run and shape aligned.
            flush_ascii(
                &mut segments,
                ascii_start_col,
                &mut ascii_text,
                &mut ascii_runs,
                &mut pending_spaces,
                window,
            );
            let mut cluster = String::with_capacity(ch.len_utf8() + zw.len() * 4);
            cluster.push(ch);
            cluster.extend(zw);
            let run = style_key.to_run(default_style, cluster.len());
            let shaped = window
                .text_system()
                .shape_line(cluster.into(), font_size, &[run], None);
            let line_baseline = (cell_height + shaped.ascent - shaped.descent) / 2.0;
            segments.push(ShapedSegment {
                start_col: col,
                line: shaped,
                baseline_adjust: baseline - line_baseline,
            });
        },
    );

    flush_ascii(
        &mut segments,
        ascii_start_col,
        &mut ascii_text,
        &mut ascii_runs,
        &mut pending_spaces,
        window,
    );

    (
        Arc::from(backgrounds),
        Arc::from(segments),
        block_in_selection,
    )
}

fn cell_colors(
    fg: TerminalColor,
    bg: TerminalColor,
    dim: bool,
    inverse: bool,
    selected: bool,
) -> (Rgba, Rgba) {
    if selected {
        return (theme::canvas(), theme::focus());
    }
    let (foreground, background) = if inverse { (bg, fg) } else { (fg, bg) };
    let mut foreground = terminal_color(foreground);
    if dim {
        foreground.a *= 0.65;
    }
    (foreground, terminal_color(background))
}

fn terminal_color(color: TerminalColor) -> Rgba {
    let (red, green, blue) = match color {
        TerminalColor::DefaultForeground => return theme::bone(),
        TerminalColor::DefaultBackground => return theme::canvas(),
        TerminalColor::Indexed(index) => {
            if let Some(color) = theme::terminal_ansi(index) {
                return color;
            }
            xterm_color(index)
        }
        TerminalColor::Rgb(red, green, blue) => (red, green, blue),
    };
    gpui::rgb((u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue))
}
