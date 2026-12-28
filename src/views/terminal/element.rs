use std::{ops::Range, sync::Arc};

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, Element, ElementId, ElementInputHandler, Entity, Font,
    FontStyle, FontWeight, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Rgba, ShapedLine, SharedString,
    StrikethroughStyle, Style, TextRun, TextStyle, UnderlineStyle, Window, fill, point, px,
    relative, size,
};

use super::TerminalSession;
use crate::services::{
    terminal::TerminalSize,
    terminal_engine::{
        CursorInfo, SelectionSnapshot, TerminalColor, TerminalCursorShape, TerminalEngine,
        cell_flags, xterm_color,
    },
    terminal_font::TerminalFont,
};
use crate::theme;

const STYLE_MASK: u8 =
    cell_flags::BOLD | cell_flags::ITALIC | cell_flags::UNDERLINE | cell_flags::STRIKETHROUGH;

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
    pub(super) fn cell_at(&self, pos: Point<Pixels>, sz: TerminalSize) -> (usize, usize, bool) {
        let x = (pos.x - self.bounds.left()) / self.cell_width;
        let y = (pos.y - self.bounds.top()) / self.cell_height;
        let col = (x.floor() as i32).clamp(0, i32::from(sz.cols) - 1) as usize;
        let row = (y.floor() as i32).clamp(0, i32::from(sz.rows) - 1) as usize;
        (
            row,
            col,
            x >= f32::from(sz.cols) || (x > 0.0 && x.fract() >= 0.5),
        )
    }

    fn terminal_size(&self) -> TerminalSize {
        TerminalSize::new(
            (self.bounds.size.height / self.cell_height)
                .floor()
                .max(1.0) as u16,
            (self.bounds.size.width / self.cell_width).floor().max(2.0) as u16,
        )
    }

    fn same_grid_layout(&self, other: &Self) -> bool {
        self.bounds.size == other.bounds.size
            && self.cell_width == other.cell_width
            && self.cell_height == other.cell_height
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FontMetricsKey(SharedString, u32, u32, u32);

#[derive(Clone, Copy, PartialEq, Eq)]
struct FrameKey(
    u64,
    bool,
    bool,
    Option<(usize, usize)>,
    Option<(usize, usize, usize)>,
    usize,
    usize,
);

#[derive(Clone, Copy)]
struct BgSpan(usize, usize, Rgba);
struct ShapedSegment(usize, ShapedLine, Pixels);

#[derive(Clone)]
struct CachedRow(u64, Arc<[BgSpan]>, Arc<[ShapedSegment]>);

impl CachedRow {
    fn empty() -> Self {
        Self(0, Arc::from([]), Arc::from([]))
    }
}

#[derive(Clone, Copy)]
struct RowMetrics<'a>(&'a [Font; 4], Pixels, Pixels, Pixels, Pixels);

/// Reusable scratch buffers kept across row shapes so shaping stays allocation-light.
#[derive(Default)]
struct ShapeScratch {
    bgs: Vec<BgSpan>,
    segs: Vec<ShapedSegment>,
    mono_text: String,
    mono_runs: Vec<(RunStyleKey, usize)>,
    text_runs: Vec<TextRun>,
    cluster: String,
    start_col: usize,
    pending_spaces: usize,
}

impl ShapeScratch {
    fn push_run(&mut self, key: RunStyleKey, len: usize) {
        if let Some((k, n)) = self.mono_runs.last_mut()
            && *k == key
        {
            *n += len;
        } else {
            self.mono_runs.push((key, len));
        }
    }

    fn push_cell(&mut self, col: usize, ch: char, key: RunStyleKey) {
        if self.mono_text.is_empty() {
            self.start_col = col;
            self.pending_spaces = 0;
        } else if self.pending_spaces > 0 {
            let n = self.pending_spaces;
            self.mono_text.extend(std::iter::repeat_n(' ', n));
            self.push_run(RunStyleKey(key.0, 0, false), n);
            self.pending_spaces = 0;
        }
        self.mono_text.push(ch);
        self.push_run(key, ch.len_utf8());
    }

    fn flush_mono(&mut self, m: RowMetrics<'_>, window: &mut Window) {
        self.pending_spaces = 0;
        if self.mono_text.is_empty() {
            self.mono_runs.clear();
            return;
        }
        self.text_runs.clear();
        self.text_runs
            .extend(self.mono_runs.drain(..).map(|(k, n)| k.to_run(m.0, n)));
        let shaped = window.text_system().shape_line(
            SharedString::new(self.mono_text.as_str()),
            m.1,
            &self.text_runs,
            Some(m.2),
        );
        self.mono_text.clear();
        self.segs
            .push(ShapedSegment(self.start_col, shaped, px(0.0)));
    }
}

/// Per-session cache for font metrics, 4 prebuilt font variants, and shaped visible rows.
/// Idle frames hit `frame_key` in O(1) with zero cell reads, zero hashing, and zero allocations.
#[derive(Default)]
pub(super) struct TerminalRenderCache {
    font_key: Option<FontMetricsKey>,
    fonts: Option<[Font; 4]>,
    appearance: Option<theme::Appearance>,
    cell_width: Pixels,
    cell_height: Pixels,
    baseline: Pixels,
    frame_key: Option<FrameKey>,
    block_in_selection: bool,
    rows: Vec<CachedRow>,
    rows_snapshot: Option<Arc<[CachedRow]>>,
    scratch: ShapeScratch,
}

impl TerminalRenderCache {
    fn clear_rows(&mut self) {
        self.rows.clear();
        self.rows_snapshot = None;
        self.frame_key = None;
    }

    pub(super) fn invalidate(&mut self) {
        self.clear_rows();
        self.appearance = None;
    }

    fn sync_metrics(
        &mut self,
        font: &TerminalFont,
        rem_size: Pixels,
        font_size: Pixels,
        appearance: theme::Appearance,
        window: &mut Window,
    ) {
        let key = FontMetricsKey(
            font.family.clone(),
            font.size.to_bits(),
            font.line_height.to_bits(),
            f32::from(rem_size).to_bits(),
        );
        if self.font_key.as_ref() != Some(&key) {
            let fonts = build_fonts(&font.family);
            let run = plain_run(1, fonts[0].clone(), theme::bone());
            let m = window
                .text_system()
                .shape_line("M".into(), font_size, &[run], None);
            // Whole-pixel advance avoids hairline seams between adjacent background runs.
            self.cell_width = m.width.round().max(px(1.0));
            self.cell_height = px(font.line_height_px()).max(m.ascent + m.descent).ceil();
            self.baseline = (self.cell_height + m.ascent - m.descent) / 2.0;
            self.fonts = Some(fonts);
            self.font_key = Some(key);
            self.clear_rows();
        }
        if self.appearance != Some(appearance) {
            self.appearance = Some(appearance);
            self.clear_rows();
        }
    }
}

pub(super) struct PrepaintState {
    geometry: TerminalGeometry,
    rows: Arc<[CachedRow]>,
    cursor: [Option<PaintQuad>; 4],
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
        let style = Style {
            size: size(relative(1.0).into(), relative(1.0).into()),
            ..Default::default()
        };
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
        let font = TerminalFont::global(cx).clone();
        let rem_size = window.rem_size();
        let font_size = theme::text_size(font.size).to_pixels(rem_size);
        let appearance = theme::appearance();

        self.session.update(cx, |s, _| {
            let cache = &mut s.rt.render_cache;
            cache.sync_metrics(&font, rem_size, font_size, appearance, window);
            let fonts = cache.fonts.as_ref().expect("font variants initialized");
            let m = RowMetrics(
                fonts,
                font_size,
                cache.cell_width,
                cache.cell_height,
                cache.baseline,
            );
            let (erows, ecols) = s.engine.visible_dims();
            let vrows = visible_count(bounds.size.height, m.3, erows);
            let vcols = visible_count(bounds.size.width, m.2, ecols);
            let cinfo = s.engine.cursor_info();
            let focused = s.focus_handle.is_focused(window);
            let cvis = !cinfo.blinking || s.cursor_visible;
            let block = (focused && cvis && cinfo.shape == TerminalCursorShape::Block)
                .then_some(cinfo.cell)
                .flatten();
            let hover =
                s.rt.ctrl_held
                    .then_some(s.rt.hovered_link.as_ref())
                    .flatten();
            let hkey = hover.map(|l| (l.0, l.1.start, l.1.end));
            let fkey = FrameKey(
                s.engine.content_generation(),
                focused,
                cvis,
                block,
                hkey,
                vrows,
                vcols,
            );
            let rows = if cache.frame_key == Some(fkey)
                && let Some(snap) = &cache.rows_snapshot
            {
                Arc::clone(snap)
            } else {
                let mut changed = cache.rows.len() != vrows;
                cache.rows.resize_with(vrows, CachedRow::empty);
                let sel = s.engine.selection_snapshot();
                cache.block_in_selection =
                    block.is_some_and(|(r, c)| s.engine.is_cell_selected(sel, r, c));
                for row in 0..vrows {
                    let bcol = block.and_then(|(r, c)| (r == row).then_some(c));
                    let hcols = hover.and_then(|l| (l.0 == row).then_some(&l.1));
                    let hash = s.engine.row_hash(row, vcols, sel, bcol, hcols) ^ 1;
                    if cache.rows[row].0 != hash {
                        changed = true;
                        let (bgs, segs) = shape_terminal_row(
                            &s.engine,
                            row,
                            vcols,
                            sel,
                            bcol,
                            hcols,
                            m,
                            &mut cache.scratch,
                            window,
                        );
                        cache.rows[row] = CachedRow(hash, bgs, segs);
                    }
                }
                cache.frame_key = Some(fkey);
                match &cache.rows_snapshot {
                    Some(snap) if !changed => Arc::clone(snap),
                    _ => {
                        let arc: Arc<[CachedRow]> = Arc::from(cache.rows.as_slice());
                        cache.rows_snapshot = Some(Arc::clone(&arc));
                        arc
                    }
                }
            };

            let cell = cinfo.cell.unwrap_or((0, 0));
            let cw = m.2 * if cinfo.wide { 2.0 } else { 1.0 };
            let cbounds = rect(
                bounds.left() + m.2 * cell.1,
                bounds.top() + m.3 * cell.0,
                cw,
                m.3,
            );
            let composition = (focused && !s.rt.ime_text.is_empty())
                .then(|| shape_composition(&s.rt.ime_text, bounds, cell, m, window));
            PrepaintState {
                geometry: TerminalGeometry {
                    bounds,
                    cell_width: m.2,
                    cell_height: m.3,
                    cursor_bounds: cbounds,
                },
                rows,
                cursor: build_cursor_quads(cinfo, cbounds, focused, cvis, cache.block_in_selection),
                composition,
                cursor_blinking: cinfo.blinking,
            }
        })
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
        let focus = self.session.read(cx).focus_handle.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.session.clone()),
            cx,
        );
        let (cw, ch) = (prepaint.geometry.cell_width, prepaint.geometry.cell_height);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for (row, CachedRow(_, bgs, _)) in prepaint.rows.iter().enumerate() {
                let y = bounds.top() + ch * row;
                for &BgSpan(col, len, color) in bgs.iter() {
                    window.paint_quad(fill(rect(bounds.left() + cw * col, y, cw * len, ch), color));
                }
            }
            for (row, CachedRow(_, _, segs)) in prepaint.rows.iter().enumerate() {
                let y = bounds.top() + ch * row;
                for ShapedSegment(col, line, adj) in segs.iter() {
                    let _ = line.paint(point(bounds.left() + cw * *col, y + *adj), ch, window, cx);
                }
            }
            for quad in prepaint.cursor.iter_mut().filter_map(Option::take) {
                window.paint_quad(quad);
            }
            if let Some((origin, line)) = &prepaint.composition {
                let _ = line.paint_background(*origin, ch, window, cx);
                let _ = line.paint(*origin, ch, window, cx);
            }
        });

        let geo = prepaint.geometry;
        let (state_changed, layout_changed) = {
            let s = self.session.read(cx);
            (
                s.rt.geometry != Some(geo) || s.rt.cursor_blinking != prepaint.cursor_blinking,
                s.rt.geometry.is_none_or(|p| !p.same_grid_layout(&geo)),
            )
        };
        let blink_changed = state_changed
            && self.session.update(cx, |s, _| {
                let changed = s.rt.cursor_blinking != prepaint.cursor_blinking;
                s.rt.geometry = Some(geo);
                s.rt.cursor_blinking = prepaint.cursor_blinking;
                changed
            });
        if blink_changed || layout_changed {
            let weak = self.session.downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |s, cx| {
                    if blink_changed {
                        s.sync_cursor_blink(cx);
                    }
                    if layout_changed && s.rt.geometry.is_some_and(|g| g.same_grid_layout(&geo)) {
                        s.engine.set_cell_size(
                            f32::from(geo.cell_width).round().max(1.0) as u16,
                            f32::from(geo.cell_height).round().max(1.0) as u16,
                        );
                        s.resize(geo.terminal_size(), cx);
                    }
                });
            });
        }
        let s1 = self.session.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, w, cx| {
            let rt = &s1.read(cx).rt;
            if phase == DispatchPhase::Bubble
                && (bounds.contains(&ev.position)
                    || rt.selecting
                    || rt.pressed_button.is_some()
                    || rt.hovered_link.is_some()
                    || rt.link_probe_task.is_some())
            {
                s1.update(cx, |s, cx| s.on_mouse_move(ev, w, cx));
            }
        });
        let s2 = self.session.clone();
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, w, cx| {
            let rt = &s2.read(cx).rt;
            if phase == DispatchPhase::Bubble && (rt.selecting || rt.pressed_button.is_some()) {
                s2.update(cx, |s, cx| s.on_mouse_up(ev, w, cx));
            }
        });
    }
}

#[inline]
fn rect(x: Pixels, y: Pixels, w: Pixels, h: Pixels) -> Bounds<Pixels> {
    Bounds::new(point(x, y), size(w, h))
}

#[inline]
fn visible_count(extent: Pixels, step: Pixels, limit: usize) -> usize {
    limit.min((f32::from(extent) / f32::from(step)).ceil().max(0.0) as usize)
}

fn plain_run(len: usize, font: Font, color: Rgba) -> TextRun {
    TextRun {
        len,
        font,
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn build_fonts(family: &SharedString) -> [Font; 4] {
    [
        (FontWeight::NORMAL, FontStyle::Normal),
        (FontWeight::BOLD, FontStyle::Normal),
        (FontWeight::NORMAL, FontStyle::Italic),
        (FontWeight::BOLD, FontStyle::Italic),
    ]
    .map(|(font_weight, font_style)| {
        TextStyle {
            font_family: family.clone(),
            font_weight,
            font_style,
            ..TextStyle::default()
        }
        .to_run(0)
        .font
    })
}

fn shape_composition(
    raw: &str,
    bounds: Bounds<Pixels>,
    cell: (usize, usize),
    m: RowMetrics<'_>,
    window: &mut Window,
) -> (Point<Pixels>, ShapedLine) {
    let text = raw.replace(['\n', '\r'], " ");
    let mut run = plain_run(text.len(), m.0[0].clone(), theme::bone());
    run.background_color = Some(theme::panel_lift().into());
    run.underline = Some(UnderlineStyle {
        thickness: px(1.0),
        color: Some(theme::focus().into()),
        ..Default::default()
    });
    let shaped = window
        .text_system()
        .shape_line(text.into(), m.1, &[run], None);
    let x = (bounds.left() + m.2 * cell.1).min((bounds.right() - shaped.width).max(bounds.left()));
    let y = bounds.top() + m.3 * cell.0 + (m.4 - (m.3 + shaped.ascent - shaped.descent) / 2.0);
    (point(x, y), shaped)
}

fn build_cursor_quads(
    info: CursorInfo,
    b: Bounds<Pixels>,
    focused: bool,
    visible: bool,
    block_in_sel: bool,
) -> [Option<PaintQuad>; 4] {
    if info.cell.is_none() || (focused && !visible) {
        return [None, None, None, None];
    }
    let outline = |c: Rgba| {
        let (w, h, t) = (b.size.width, b.size.height, px(1.0));
        [
            Some(fill(rect(b.left(), b.top(), w, t), c)),
            Some(fill(rect(b.left(), b.bottom() - t, w, t), c)),
            Some(fill(rect(b.left(), b.top(), t, h), c)),
            Some(fill(rect(b.right() - t, b.top(), t, h), c)),
        ]
    };
    let bar = |x, y, w, h| {
        [
            Some(fill(rect(x, y, w, h), theme::focus())),
            None,
            None,
            None,
        ]
    };
    if !focused {
        return outline(theme::ash());
    }
    match info.shape {
        TerminalCursorShape::Block if block_in_sel => outline(theme::focus()),
        TerminalCursorShape::Block => [None, None, None, None],
        TerminalCursorShape::Beam => bar(b.left(), b.top(), px(2.0), b.size.height),
        TerminalCursorShape::Underline => {
            bar(b.left(), b.bottom() - px(2.0), b.size.width, px(2.0))
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RunStyleKey(Rgba, u8, bool);

impl RunStyleKey {
    #[inline]
    fn to_run(self, fonts: &[Font; 4], len: usize) -> TextRun {
        let idx = usize::from(self.1 & cell_flags::BOLD != 0)
            | (usize::from(self.1 & cell_flags::ITALIC != 0) << 1);
        let mut run = plain_run(len, fonts[idx].clone(), self.0);
        if (self.1 & cell_flags::UNDERLINE != 0) || self.2 {
            let color = Some(if self.2 { theme::focus() } else { self.0 }.into());
            run.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                color,
                ..Default::default()
            });
        }
        if self.1 & cell_flags::STRIKETHROUGH != 0 {
            run.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(self.0.into()),
            });
        }
        run
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_terminal_row(
    engine: &TerminalEngine,
    row: usize,
    max_cols: usize,
    selection: SelectionSnapshot,
    block_col: Option<usize>,
    hover_cols: Option<&Range<usize>>,
    m: RowMetrics<'_>,
    scratch: &mut ShapeScratch,
    window: &mut Window,
) -> (Arc<[BgSpan]>, Arc<[ShapedSegment]>) {
    let default_bg = theme::canvas();
    scratch.bgs.clear();
    scratch.segs.clear();
    scratch.mono_text.clear();
    scratch.mono_runs.clear();
    scratch.pending_spaces = 0;

    engine.for_each_row_cell(
        row,
        max_cols,
        selection,
        |col, ch, zw, fg_r, bg_r, flags, sel| {
            let (wide, spacer) = (
                flags & cell_flags::WIDE != 0,
                flags & cell_flags::WIDE_SPACER != 0,
            );
            let hover = hover_cols.is_some_and(|cols| cols.contains(&col));
            let (mut fg, mut bg) = cell_colors(
                fg_r,
                bg_r,
                flags & cell_flags::DIM != 0,
                flags & cell_flags::INVERSE != 0,
                sel,
            );
            if hover && !sel {
                fg = theme::focus();
            }
            if block_col == Some(col) || (spacer && col > 0 && block_col == Some(col - 1)) {
                (fg, bg) = if sel {
                    (theme::focus(), theme::canvas())
                } else {
                    (theme::canvas(), theme::focus())
                };
            }
            if bg != default_bg {
                if let Some(last) = scratch.bgs.last_mut()
                    && last.0 + last.1 == col
                    && last.2 == bg
                {
                    last.1 += 1;
                } else {
                    scratch.bgs.push(BgSpan(col, 1, bg));
                }
            }
            let plain_space = ch == ' '
                && zw.is_empty()
                && (flags & (cell_flags::UNDERLINE | cell_flags::STRIKETHROUGH) == 0)
                && !hover;
            if spacer || plain_space {
                if !scratch.mono_text.is_empty() {
                    if !spacer && scratch.pending_spaces < 8 {
                        scratch.pending_spaces += 1;
                    } else {
                        scratch.flush_mono(m, window);
                    }
                }
                return;
            }
            let style = RunStyleKey(fg, flags & STYLE_MASK, hover);
            // Fast path: single-width cells without combining marks coalesce into one shaped line.
            if !wide && zw.is_empty() && !ch.is_control() {
                scratch.push_cell(col, ch, style);
                return;
            }
            scratch.flush_mono(m, window);
            scratch.cluster.clear();
            scratch.cluster.push(ch);
            scratch.cluster.extend(zw);
            let run = style.to_run(m.0, scratch.cluster.len());
            let shaped = window.text_system().shape_line(
                SharedString::new(scratch.cluster.as_str()),
                m.1,
                &[run],
                None,
            );
            let adj = m.4 - (m.3 + shaped.ascent - shaped.descent) / 2.0;
            scratch.segs.push(ShapedSegment(col, shaped, adj));
        },
    );

    scratch.flush_mono(m, window);
    (
        Arc::from(scratch.bgs.as_slice()),
        Arc::from_iter(scratch.segs.drain(..)),
    )
}

fn cell_colors(
    fg: TerminalColor,
    bg: TerminalColor,
    dim: bool,
    inv: bool,
    sel: bool,
) -> (Rgba, Rgba) {
    if sel {
        return (theme::canvas(), theme::focus());
    }
    let (fg, bg) = if inv { (bg, fg) } else { (fg, bg) };
    let mut fg = terminal_color(fg);
    if dim {
        fg.a *= 0.65;
    }
    (fg, terminal_color(bg))
}

fn terminal_color(color: TerminalColor) -> Rgba {
    let (r, g, b) = match color {
        TerminalColor::DefaultForeground => return theme::bone(),
        TerminalColor::DefaultBackground => return theme::canvas(),
        TerminalColor::Indexed(i) => match theme::terminal_ansi(i) {
            Some(c) => return c,
            None => xterm_color(i),
        },
        TerminalColor::Rgb(r, g, b) => (r, g, b),
    };
    gpui::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b))
}
