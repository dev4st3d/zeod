//! Custom virtualized GPUI code editor element with line-number gutter,
//! optional soft wrap, syntax highlighting, selections, bracket matching,
//! indent guides, IME composition, and interactive scrollbars.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, Element, ElementId, ElementInputHandler, Entity,
    GlobalElementId, HighlightStyle, InspectorElementId, IntoElement, LayoutId, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, Rgba, ShapedLine, SharedString, Style, TextRun,
    TextStyle, UnderlineStyle, Window, fill, point, px, quad, relative, size,
};
use gpui_component::{RopeExt, Theme};

use super::FileEditor;
use super::buffer::{
    EditDelta, TextBuffer, byte_for_visual_column, clamp_char_boundary_floor, expand_tabs,
    expanded_byte_to_original, map_orig_to_exp, visual_column,
};
use super::highlight::EditorSyntax;
use crate::services::terminal_font::TerminalFont;
use crate::theme;

pub(super) const TOP_PAD: f32 = 8.0;
const TEXT_LEFT_PAD: f32 = 12.0;
const GUTTER_LEFT_PAD: f32 = 12.0;
const GUTTER_RIGHT_PAD: f32 = 14.0;
const SCROLLBAR_SIZE: f32 = 10.0;
const SCROLLBAR_THUMB_THICKNESS: f32 = 6.0;
const MIN_THUMB_LEN: f32 = 28.0;

#[derive(Clone, Debug)]
pub(super) struct VisualRow {
    pub(super) line_idx: usize,
    pub(super) byte_start: usize,
    pub(super) byte_end: usize,
    pub(super) is_first: bool,
}

#[derive(Default)]
pub(super) struct LayoutCache {
    version: Option<u64>,
    tab_width: usize,
    max_line_cols: usize,
    max_line_idx: usize,
    wrap_version: Option<u64>,
    wrap_cols: usize,
    wrap_tab_width: usize,
    wrapped_rows: Vec<VisualRow>,
    line_first_row: Vec<usize>,
}

impl LayoutCache {
    pub(super) fn clear(&mut self) {
        self.version = None;
        self.wrap_version = None;
    }

    /// Incrementally updates `max_line_cols` and `wrapped_rows` on single-line edits.
    /// Returns `true` if row indices at or after `delta.start_line` may have shifted.
    pub(super) fn apply_edit(
        &mut self,
        buffer: &TextBuffer,
        prev_version: u64,
        delta: EditDelta,
        tab_width: usize,
    ) -> bool {
        let tw = tab_width.max(1);
        if !delta.is_single_line() {
            self.clear();
            return true;
        }
        let line_idx = delta.start_line;
        let line = buffer.line(line_idx);
        if self.version == Some(prev_version) && self.tab_width == tw {
            let cols = line_visual_cols(&line, tw);
            if cols >= self.max_line_cols {
                (self.max_line_cols, self.max_line_idx, self.version) =
                    (cols, line_idx, Some(buffer.version()));
            } else if line_idx != self.max_line_idx {
                self.version = Some(buffer.version());
            } else {
                self.version = None;
            }
        }
        if self.wrap_version == Some(prev_version)
            && self.wrap_tab_width == tw
            && line_idx < self.line_first_row.len()
        {
            let start = self.line_first_row[line_idx];
            let end = self
                .line_first_row
                .get(line_idx + 1)
                .copied()
                .unwrap_or(self.wrapped_rows.len());
            let mut new_rows = Vec::new();
            push_wrapped_line(line_idx, &line, self.wrap_cols, tw, &mut new_rows);
            let diff = new_rows.len() as isize - (end - start) as isize;
            self.wrapped_rows.splice(start..end, new_rows);
            self.wrap_version = Some(buffer.version());
            if diff != 0 {
                for first in &mut self.line_first_row[line_idx + 1..] {
                    *first = (*first as isize + diff) as usize;
                }
                return true;
            }
            return false;
        }
        if self.wrap_version.is_some() {
            self.wrap_version = None;
            return true;
        }
        false
    }

    pub(super) fn max_line_cols(&mut self, buffer: &TextBuffer, tab_width: usize) -> usize {
        let tw = tab_width.max(1);
        if self.version != Some(buffer.version()) || self.tab_width != tw {
            let (mut max_cols, mut max_idx) = (0usize, 0usize);
            for (idx, slice) in buffer.rope().iter_lines().enumerate() {
                let cols = line_visual_cols(&Cow::from(slice), tw);
                if cols >= max_cols {
                    (max_cols, max_idx) = (cols, idx);
                }
            }
            (
                self.version,
                self.tab_width,
                self.max_line_cols,
                self.max_line_idx,
            ) = (Some(buffer.version()), tw, max_cols, max_idx);
        }
        self.max_line_cols
    }

    pub(super) fn ensure_wrap(&mut self, buffer: &TextBuffer, wrap_cols: usize, tab_width: usize) {
        let (wc, tw) = (wrap_cols.max(8), tab_width.max(1));
        if self.wrap_version == Some(buffer.version())
            && self.wrap_cols == wc
            && self.wrap_tab_width == tw
            && !self.wrapped_rows.is_empty()
        {
            return;
        }
        self.wrapped_rows.clear();
        self.line_first_row.clear();
        self.line_first_row.reserve(buffer.line_count());
        for (li, slice) in buffer.rope().iter_lines().enumerate() {
            self.line_first_row.push(self.wrapped_rows.len());
            push_wrapped_line(li, &Cow::from(slice), wc, tw, &mut self.wrapped_rows);
        }
        (self.wrap_version, self.wrap_cols, self.wrap_tab_width) = (Some(buffer.version()), wc, tw);
    }

    pub(super) fn total_rows(&self, buffer: &TextBuffer, soft_wrap: bool) -> usize {
        if soft_wrap {
            self.wrapped_rows.len().max(1)
        } else {
            buffer.line_count().max(1)
        }
    }

    pub(super) fn row(&self, buffer: &TextBuffer, soft_wrap: bool, row_idx: usize) -> VisualRow {
        if soft_wrap {
            self.wrapped_rows
                .get(row_idx)
                .cloned()
                .unwrap_or(VisualRow {
                    line_idx: 0,
                    byte_start: 0,
                    byte_end: 0,
                    is_first: true,
                })
        } else {
            let line_idx = row_idx.min(buffer.line_count().saturating_sub(1));
            VisualRow {
                line_idx,
                byte_start: 0,
                byte_end: buffer.line_len(line_idx),
                is_first: true,
            }
        }
    }

    pub(super) fn row_for_line_col(
        &self,
        soft_wrap: bool,
        line_idx: usize,
        col_byte: usize,
    ) -> usize {
        if !soft_wrap {
            return line_idx;
        }
        let Some(&first) = self.line_first_row.get(line_idx) else {
            return self.wrapped_rows.len().saturating_sub(1);
        };
        let mut idx = first;
        while idx + 1 < self.wrapped_rows.len()
            && self.wrapped_rows[idx + 1].line_idx == line_idx
            && col_byte >= self.wrapped_rows[idx + 1].byte_start
        {
            idx += 1;
        }
        idx
    }
}

fn line_visual_cols(line: &str, tab_width: usize) -> usize {
    if line.contains('\t') {
        visual_column(line, line.len(), tab_width)
    } else {
        line.chars().count()
    }
}

fn push_wrapped_line(
    line_idx: usize,
    line: &str,
    wrap_cols: usize,
    tab_width: usize,
    out: &mut Vec<VisualRow>,
) {
    if line.is_empty() {
        out.push(VisualRow {
            line_idx,
            byte_start: 0,
            byte_end: 0,
            is_first: true,
        });
        return;
    }
    let (mut start, mut is_first) = (0usize, true);
    while start < line.len() {
        let end = next_wrap_break(line, start, wrap_cols, tab_width);
        out.push(VisualRow {
            line_idx,
            byte_start: start,
            byte_end: end,
            is_first,
        });
        (start, is_first) = (end, false);
    }
}

fn next_wrap_break(line: &str, start: usize, max_cols: usize, tab_width: usize) -> usize {
    let (mut col, mut last_space, mut last_end) = (0usize, None, start);
    for (rel, ch) in line[start..].char_indices() {
        let next = start + rel + ch.len_utf8();
        let w = if ch == '\t' {
            tab_width - (col % tab_width)
        } else {
            1
        };
        if col + w > max_cols && last_end > start {
            return last_space.filter(|&b| b > start).unwrap_or(last_end);
        }
        (col, last_end) = (col + w, next);
        if (ch == ' ' || ch == '\t') && col >= max_cols / 2 {
            last_space = Some(next);
        }
    }
    line.len()
}

#[derive(Clone, PartialEq, Eq)]
struct FontKey {
    family: SharedString,
    size_bits: u32,
    line_height_bits: u32,
    rem_bits: u32,
}

#[derive(Clone)]
struct CachedCodeRow {
    line_idx: usize,
    line_slice: SharedString,
    orig_to_exp: Option<Arc<[usize]>>,
    shaped: ShapedLine,
}

#[derive(Default)]
pub(super) struct EditorRenderCache {
    font_key: Option<FontKey>,
    char_width: f32,
    line_height: f32,
    baseline: Pixels,
    code_key: Option<(u64, theme::Appearance, usize, usize)>,
    code_buf_version: Option<u64>,
    code_rows: HashMap<usize, CachedCodeRow>,
    line_num_appearance: Option<theme::Appearance>,
    line_numbers: HashMap<(usize, bool), ShapedLine>,
    bracket_key: Option<(u64, usize)>,
    matching_bracket: Option<(usize, usize)>,
}

impl EditorRenderCache {
    pub(super) fn clear_code(&mut self) {
        self.code_rows.clear();
        self.code_buf_version = None;
    }

    pub(super) fn invalidate_edit(&mut self, new_ver: u64, delta: EditDelta, rows_shifted: bool) {
        if rows_shifted || !delta.is_single_line() {
            self.code_rows
                .retain(|_, row| row.line_idx < delta.start_line);
        } else {
            self.code_rows
                .retain(|_, row| row.line_idx != delta.start_line);
        }
        self.code_buf_version = Some(new_ver);
    }

    pub(super) fn invalidate_from_line(&mut self, new_ver: u64, start_line: usize) {
        self.code_rows.retain(|_, row| row.line_idx < start_line);
        self.code_buf_version = Some(new_ver);
    }

    fn sync_font(
        &mut self,
        font_key: FontKey,
        font_size: Pixels,
        line_h_px: f32,
        base_run: &TextRun,
        window: &mut Window,
    ) {
        if self.font_key.as_ref() != Some(&font_key) {
            let m = window.text_system().shape_line(
                "0".into(),
                font_size,
                &[plain_run(base_run, 1)],
                None,
            );
            self.char_width = f32::from(m.width).max(4.0);
            self.line_height = line_h_px
                .max(f32::from(m.ascent + m.descent).ceil() + 2.0)
                .max(12.0);
            self.baseline = line_baseline(px(self.line_height), &m);
            self.font_key = Some(font_key);
            self.code_rows.clear();
            self.line_numbers.clear();
        }
    }

    fn prune(&mut self, first_row: usize, end_row: usize, first_line: usize, last_line: usize) {
        if self.code_rows.len() > 256 {
            let (lo, hi) = (first_row.saturating_sub(64), end_row + 64);
            self.code_rows.retain(|&row, _| row >= lo && row <= hi);
        }
        if self.line_numbers.len() > 256 {
            let (lo, hi) = (first_line.saturating_sub(64), last_line + 64);
            self.line_numbers
                .retain(|&(line, _), _| line >= lo && line <= hi);
        }
    }
}

struct VisibleRowMetrics {
    row_idx: usize,
    line_idx: usize,
    byte_start: usize,
    byte_end: usize,
    line_slice: SharedString,
    orig_to_exp: Option<Arc<[usize]>>,
    shaped: ShapedLine,
    origin: Point<Pixels>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollbarMetrics {
    pub(super) track: Bounds<Pixels>,
    pub(super) thumb: Bounds<Pixels>,
    pub(super) max_scroll: f32,
}

pub(super) struct EditorGeometry {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) text_bounds: Bounds<Pixels>,
    pub(super) gutter_width: f32,
    pub(super) line_height: f32,
    pub(super) char_width: f32,
    pub(super) tab_width: usize,
    pub(super) max_scroll_y: f32,
    pub(super) max_scroll_x: f32,
    pub(super) visible_rows_count: usize,
    pub(super) cursor_bounds: Bounds<Pixels>,
    pub(super) v_scrollbar: Option<ScrollbarMetrics>,
    pub(super) h_scrollbar: Option<ScrollbarMetrics>,
    visible_rows: Vec<VisibleRowMetrics>,
}

impl EditorGeometry {
    fn row_at_y(
        &self,
        y: Pixels,
        buffer: &TextBuffer,
        scroll_y: f32,
        soft_wrap: bool,
        layout: &LayoutCache,
    ) -> usize {
        let rel_y = f32::from(y - self.bounds.top()) - TOP_PAD + scroll_y;
        if rel_y < 0.0 {
            0
        } else {
            ((rel_y / self.line_height).floor() as usize)
                .min(layout.total_rows(buffer, soft_wrap).saturating_sub(1))
        }
    }

    pub(super) fn byte_at_point(
        &self,
        pos: Point<Pixels>,
        buffer: &TextBuffer,
        scroll_x: f32,
        scroll_y: f32,
        soft_wrap: bool,
        layout: &LayoutCache,
    ) -> usize {
        let row_idx = self.row_at_y(pos.y, buffer, scroll_y, soft_wrap, layout);
        if let Some(m) = self.visible_rows.iter().find(|r| r.row_idx == row_idx) {
            let local_x = (pos.x - self.text_bounds.left() + px(scroll_x)).max(px(0.0));
            let orig_rel = expanded_byte_to_original(
                &m.line_slice,
                m.orig_to_exp.as_deref(),
                m.shaped.closest_index_for_x(local_x),
            );
            return buffer.line_start_byte(m.line_idx) + (m.byte_start + orig_rel).min(m.byte_end);
        }
        let row = layout.row(buffer, soft_wrap, row_idx);
        let line = buffer.line(row.line_idx);
        let slice = &line[row.byte_start.min(line.len())..row.byte_end.min(line.len())];
        let cols = ((f32::from(pos.x - self.text_bounds.left()) + scroll_x).max(0.0)
            / self.char_width.max(1.0))
        .round() as usize;
        buffer.line_start_byte(row.line_idx)
            + row.byte_start
            + byte_for_visual_column(slice, cols, self.tab_width)
    }

    pub(super) fn line_at_y(
        &self,
        y: Pixels,
        buffer: &TextBuffer,
        scroll_y: f32,
        soft_wrap: bool,
        layout: &LayoutCache,
    ) -> usize {
        layout
            .row(
                buffer,
                soft_wrap,
                self.row_at_y(y, buffer, scroll_y, soft_wrap, layout),
            )
            .line_idx
    }

    pub(super) fn is_in_gutter(&self, pos: Point<Pixels>) -> bool {
        pos.x >= self.bounds.left() && pos.x < self.bounds.left() + px(self.gutter_width)
    }
}

pub(super) struct PrepaintState {
    geometry: Option<EditorGeometry>,
    text_quads: Vec<PaintQuad>,
    caret_quads: Vec<PaintQuad>,
    composition: Option<(Point<Pixels>, ShapedLine)>,
    gutter_quads: Vec<PaintQuad>,
    line_numbers: Vec<(Point<Pixels>, ShapedLine)>,
    scrollbar_quads: Vec<PaintQuad>,
    baseline: Pixels,
    clamped_scroll_x: f32,
    clamped_scroll_y: f32,
}

pub(super) struct EditorElement {
    pub(super) editor: Entity<FileEditor>,
}

impl IntoElement for EditorElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

#[inline]
fn line_baseline(line_height: Pixels, shaped: &ShapedLine) -> Pixels {
    (line_height + shaped.ascent - shaped.descent) / 2.0
}

#[inline]
fn x_at(
    text_left: Pixels,
    shaped: &ShapedLine,
    map: Option<&[usize]>,
    rel_byte: usize,
    scroll_x: f32,
) -> Pixels {
    text_left + shaped.x_for_index(map_orig_to_exp(map, rel_byte)) - px(scroll_x)
}

#[inline]
fn bordered_rect(rect: Bounds<Pixels>, bg: Rgba, border: Rgba) -> PaintQuad {
    quad(rect, px(0.0), bg, px(1.0), border, gpui::BorderStyle::Solid)
}

#[allow(clippy::too_many_arguments)]
fn row_x_span(
    text_left: Pixels,
    shaped: &ShapedLine,
    map: Option<&[usize]>,
    line_slice: &str,
    row_doc_start: usize,
    span_start: usize,
    span_end: usize,
    scroll_x: f32,
) -> (Pixels, Pixels) {
    let s = clamp_char_boundary_floor(line_slice, span_start.saturating_sub(row_doc_start));
    let e = clamp_char_boundary_floor(
        line_slice,
        span_end.saturating_sub(row_doc_start).min(line_slice.len()),
    );
    (
        x_at(text_left, shaped, map, s, scroll_x),
        x_at(text_left, shaped, map, e, scroll_x),
    )
}

#[allow(clippy::too_many_arguments)]
fn layout_scrollbar(
    vertical: bool,
    track: Bounds<Pixels>,
    viewport: f32,
    content: f32,
    scroll: f32,
    max_scroll: f32,
    active: bool,
    quads: &mut Vec<PaintQuad>,
) -> ScrollbarMetrics {
    let track_len = f32::from(if vertical {
        track.size.height
    } else {
        track.size.width
    })
    .max(1.0);
    let thumb_len =
        ((viewport / content.max(1.0)) * track_len).clamp(MIN_THUMB_LEN.min(track_len), track_len);
    let offset = if max_scroll > 0.0 {
        (scroll / max_scroll) * (track_len - thumb_len).max(0.0)
    } else {
        0.0
    };
    let pad = (SCROLLBAR_SIZE - SCROLLBAR_THUMB_THICKNESS) * 0.5;
    let thumb = if vertical {
        Bounds::new(
            point(track.left() + px(pad), track.top() + px(offset)),
            size(px(SCROLLBAR_THUMB_THICKNESS), px(thumb_len)),
        )
    } else {
        Bounds::new(
            point(track.left() + px(offset), track.top() + px(pad)),
            size(px(thumb_len), px(SCROLLBAR_THUMB_THICKNESS)),
        )
    };
    quads.push(fill(track, theme::canvas()));
    quads.push(fill(
        thumb,
        if active { theme::ash() } else { theme::edge() },
    ));
    ScrollbarMetrics {
        track,
        thumb,
        max_scroll,
    }
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some("file-editor-canvas".into())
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
        let rem_size = window.rem_size();
        let font_size = theme::text_size(font.size).to_pixels(rem_size);
        let font_line_h = font.line_height_px();
        let font_key = FontKey {
            family: font.family.clone(),
            size_bits: font.size.to_bits(),
            line_height_bits: font.line_height.to_bits(),
            rem_bits: f32::from(rem_size).to_bits(),
        };
        let base_run = TextStyle {
            color: theme::bone().into(),
            font_family: font.family.clone(),
            font_size: font_size.into(),
            ..TextStyle::default()
        }
        .to_run(0);
        let appearance = theme::appearance();
        let highlight_theme = cx.try_global::<Theme>().map(|t| t.highlight_theme.clone());

        self.editor.update(cx, |editor, _| {
            let read_only = editor.is_read_only();
            let cache = &mut editor.render_cache;
            cache.sync_font(font_key, font_size, font_line_h, &base_run, window);
            if cache.line_num_appearance != Some(appearance) {
                cache.line_num_appearance = Some(appearance);
                cache.line_numbers.clear();
            }

            let buffer = &editor.doc.buffer;
            let (buf_ver, selection) = (buffer.version(), editor.doc.selection);
            if cache.bracket_key != Some((buf_ver, selection.head)) {
                cache.matching_bracket = buffer.matching_bracket(selection.head);
                cache.bracket_key = Some((buf_ver, selection.head));
            }

            let (cw, lh, baseline, matching_bracket) = (
                cache.char_width,
                cache.line_height,
                cache.baseline,
                cache.matching_bracket,
            );
            let digits = ((buffer.line_count().max(1) as f64).log10().floor() as usize + 1).max(3);
            let gutter_w = (GUTTER_LEFT_PAD + digits as f32 * cw + GUTTER_RIGHT_PAD).ceil();
            let (canvas_w, canvas_h) = (
                f32::from(bounds.size.width).max(1.0),
                f32::from(bounds.size.height).max(1.0),
            );
            let raw_text_w = (canvas_w - gutter_w - TEXT_LEFT_PAD - SCROLLBAR_SIZE).max(32.0);
            let (soft_wrap, tab_width) = (editor.ui.soft_wrap, editor.doc.indent.width.max(1));
            let wrap_cols = if soft_wrap {
                (raw_text_w / cw).floor().max(8.0) as usize
            } else {
                0
            };
            let max_cols = if soft_wrap {
                editor.layout.ensure_wrap(buffer, wrap_cols, tab_width);
                0
            } else {
                editor.layout.max_line_cols(buffer, tab_width)
            };

            let code_key = (
                editor.ui.syntax_installed_generation,
                appearance,
                tab_width,
                wrap_cols,
            );
            if cache.code_key != Some(code_key) || cache.code_buf_version != Some(buf_ver) {
                cache.code_rows.clear();
                (cache.code_key, cache.code_buf_version) = (Some(code_key), Some(buf_ver));
            }

            let total_rows = editor.layout.total_rows(buffer, soft_wrap);
            let (head_line, head_col) = buffer.byte_to_line_col(selection.head);
            let head_row = editor
                .layout
                .row_for_line_col(soft_wrap, head_line, head_col);

            let content_w = if soft_wrap {
                raw_text_w
            } else {
                (max_cols as f32 + 4.0) * cw
            };
            let needs_h_bar = !soft_wrap && content_w > raw_text_w + 1.0;
            let text_h =
                (canvas_h - TOP_PAD - if needs_h_bar { SCROLLBAR_SIZE } else { 0.0 }).max(lh);
            let content_h = total_rows as f32 * lh;
            let past_end = if total_rows > 1 {
                (text_h * 0.5).floor()
            } else {
                0.0
            };
            let max_scroll_y = (content_h + past_end - text_h).max(0.0);
            let max_scroll_x = if soft_wrap {
                0.0
            } else {
                (content_w - raw_text_w).max(0.0)
            };
            let (scroll_y, scroll_x) = (
                editor.ui.scroll_y.clamp(0.0, max_scroll_y),
                editor.ui.scroll_x.clamp(0.0, max_scroll_x),
            );

            let text_bounds = Bounds::new(
                point(bounds.left() + px(gutter_w + TEXT_LEFT_PAD), bounds.top()),
                size(
                    px(raw_text_w.max(1.0)),
                    px((canvas_h - if needs_h_bar { SCROLLBAR_SIZE } else { 0.0 }).max(1.0)),
                ),
            );
            let first_row = ((scroll_y - TOP_PAD) / lh).floor().max(0.0) as usize;
            let visible_rows_count = (text_h / lh).ceil().max(1.0) as usize;
            let end_row = (first_row + visible_rows_count + 2).min(total_rows);
            let row_span = end_row.saturating_sub(first_row);

            cache.prune(
                first_row,
                end_row,
                editor.layout.row(buffer, soft_wrap, first_row).line_idx,
                editor
                    .layout
                    .row(buffer, soft_wrap, end_row.saturating_sub(1))
                    .line_idx,
            );

            // Single syntax query per frame spanning only cache-miss visible lines.
            let mut miss_range: Option<(usize, usize)> = None;
            let mut vrows = Vec::with_capacity(row_span);
            let (mut prev_li, mut prev_ls) = (usize::MAX, 0usize);
            for row_idx in first_row..end_row {
                let vrow = editor.layout.row(buffer, soft_wrap, row_idx);
                let lstart = if vrow.line_idx == prev_li {
                    prev_ls
                } else if prev_li != usize::MAX && vrow.line_idx == prev_li + 1 {
                    prev_ls += buffer.line_len(prev_li) + 1;
                    prev_li = vrow.line_idx;
                    prev_ls
                } else {
                    prev_li = vrow.line_idx;
                    prev_ls = buffer.line_start_byte(vrow.line_idx);
                    prev_ls
                };
                if !cache.code_rows.contains_key(&row_idx) {
                    let lend = lstart + buffer.line_len(vrow.line_idx);
                    miss_range = Some(
                        miss_range.map_or((lstart, lend), |(s, e)| (s.min(lstart), e.max(lend))),
                    );
                }
                vrows.push((row_idx, vrow, lstart));
            }
            let frame_styles = match (miss_range, highlight_theme.as_ref()) {
                (Some((s, e)), Some(ht)) if s < e => editor.syntax.range_styles(s, e, ht),
                _ => Vec::new(),
            };

            let focused = editor.focus_handle.is_focused(window);
            let (sel_start, sel_end) = (selection.start(), selection.end());
            let (active_line_bg, selection_bg, bracket_bg) =
                (theme::floor(), theme::selection(), theme::panel_hover());
            let mut guide_c = theme::edge_soft();
            guide_c.a *= 0.45;
            let mut search_bg = theme::modified();
            search_bg.a *= 0.22;
            let mut active_search_bg = theme::modified();
            active_search_bg.a *= 0.40;
            let mut bracket_border = theme::edge_hard();
            bracket_border.a *= 0.60;

            let (mut text_quads, mut caret_quads) = (Vec::new(), Vec::new());
            let mut line_numbers = Vec::with_capacity(row_span);
            let mut visible_rows = Vec::with_capacity(row_span);
            let mut cursor_bounds = Bounds::new(
                point(text_bounds.left(), bounds.top() + px(TOP_PAD)),
                size(px(2.0), px(lh)),
            );
            let mut composition: Option<(Point<Pixels>, ShapedLine)> = None;
            let (mut cached_spans_line, mut cached_line_spans) = (usize::MAX, Vec::new());

            for (row_idx, vrow, line_doc_start) in vrows {
                let y = bounds.top() + px(TOP_PAD + row_idx as f32 * lh - scroll_y);
                let line_full = buffer.line(vrow.line_idx);
                let (s_start, s_end) = (
                    vrow.byte_start.min(line_full.len()),
                    vrow.byte_end.min(line_full.len()),
                );
                let line_slice = &line_full[s_start..s_end];

                if vrow.line_idx == head_line {
                    text_quads.push(fill(
                        Bounds::new(
                            point(bounds.left() + px(gutter_w), y),
                            size(px((canvas_w - gutter_w).max(1.0)), px(lh)),
                        ),
                        active_line_bg,
                    ));
                }

                if vrow.is_first {
                    let ws = line_full
                        .bytes()
                        .take_while(|&b| b == b' ' || b == b'\t')
                        .count();
                    if ws > 0 && ws < line_full.len() {
                        let leading_cols = visual_column(&line_full, ws, tab_width);
                        let mut stop = tab_width;
                        while stop <= leading_cols {
                            let gx =
                                text_bounds.left() + px((stop - tab_width) as f32 * cw - scroll_x);
                            if gx >= text_bounds.left() && gx < bounds.right() {
                                text_quads.push(fill(
                                    Bounds::new(point(gx, y), size(px(1.0), px(lh))),
                                    guide_c,
                                ));
                            }
                            stop += tab_width;
                        }
                    }
                }

                let cached = cache.code_rows.entry(row_idx).or_insert_with(|| {
                    let (expanded, orig_to_exp) = expand_tabs(line_slice, tab_width);
                    let shaped = if expanded.is_empty() {
                        window
                            .text_system()
                            .shape_line("".into(), font_size, &[], None)
                    } else {
                        if cached_spans_line != vrow.line_idx {
                            cached_line_spans = EditorSyntax::slice_line_styles(
                                &frame_styles,
                                line_doc_start,
                                &line_full,
                            );
                            cached_spans_line = vrow.line_idx;
                        }
                        let runs = build_text_runs(
                            &expanded,
                            orig_to_exp.as_deref(),
                            s_start..s_end,
                            &cached_line_spans,
                            &base_run,
                        );
                        window.text_system().shape_line(
                            expanded.into_owned().into(),
                            font_size,
                            &runs,
                            None,
                        )
                    };
                    CachedCodeRow {
                        line_idx: vrow.line_idx,
                        line_slice: SharedString::from(line_slice.to_owned()),
                        orig_to_exp: orig_to_exp.map(Arc::from),
                        shaped,
                    }
                });
                let (shaped, orig_to_exp, cached_slice) = (
                    cached.shaped.clone(),
                    cached.orig_to_exp.clone(),
                    cached.line_slice.clone(),
                );
                let map = orig_to_exp.as_deref();
                let (row_doc_start, row_doc_end) =
                    (line_doc_start + s_start, line_doc_start + s_end);
                let row_has_nl =
                    s_end == line_full.len() && vrow.line_idx + 1 < buffer.line_count();

                if !editor.search.matches.is_empty() {
                    let first_m = editor
                        .search
                        .matches
                        .partition_point(|m| m.end <= row_doc_start);
                    for (off, m) in editor.search.matches[first_m..].iter().enumerate() {
                        if m.start >= row_doc_end {
                            break;
                        }
                        let s_rel = clamp_char_boundary_floor(
                            line_slice,
                            m.start.saturating_sub(row_doc_start),
                        );
                        let e_rel = clamp_char_boundary_floor(
                            line_slice,
                            m.end.saturating_sub(row_doc_start).min(line_slice.len()),
                        );
                        if s_rel < e_rel {
                            let x0 = x_at(text_bounds.left(), &shaped, map, s_rel, scroll_x);
                            let x1 = x_at(text_bounds.left(), &shaped, map, e_rel, scroll_x);
                            let rect =
                                Bounds::new(point(x0, y), size((x1 - x0).max(px(2.0)), px(lh)));
                            text_quads.push(if editor.search.active_match == Some(first_m + off) {
                                bordered_rect(rect, active_search_bg, theme::modified())
                            } else {
                                fill(rect, search_bg)
                            });
                        }
                    }
                }

                if sel_start < sel_end
                    && sel_end > row_doc_start
                    && sel_start < row_doc_end + usize::from(row_has_nl)
                {
                    let (x0, mut x1) = row_x_span(
                        text_bounds.left(),
                        &shaped,
                        map,
                        line_slice,
                        row_doc_start,
                        sel_start,
                        sel_end,
                        scroll_x,
                    );
                    if sel_end > row_doc_end && row_has_nl {
                        x1 += px(cw * 0.65);
                    }
                    if x1 > x0 {
                        text_quads.push(fill(
                            Bounds::new(point(x0, y), size(x1 - x0, px(lh))),
                            selection_bg,
                        ));
                    }
                }

                if let Some((b0, b1)) = matching_bracket {
                    for b in [b0, b1] {
                        if b >= row_doc_start && b < row_doc_end {
                            let s_rel = b - row_doc_start;
                            let e_rel = (s_rel
                                + line_slice[s_rel..].chars().next().map_or(1, char::len_utf8))
                            .min(line_slice.len());
                            let x0 = x_at(text_bounds.left(), &shaped, map, s_rel, scroll_x);
                            let x1 = x_at(text_bounds.left(), &shaped, map, e_rel, scroll_x);
                            text_quads.push(bordered_rect(
                                Bounds::new(point(x0, y), size((x1 - x0).max(px(cw)), px(lh))),
                                bracket_bg,
                                bracket_border,
                            ));
                        }
                    }
                }

                if row_idx == head_row {
                    let rel_col = clamp_char_boundary_floor(
                        line_slice,
                        head_col.saturating_sub(s_start).min(line_slice.len()),
                    );
                    let cx_pos = x_at(text_bounds.left(), &shaped, map, rel_col, scroll_x);
                    cursor_bounds = Bounds::new(point(cx_pos, y), size(px(2.0), px(lh)));
                    if focused && editor.ui.cursor_visible && !read_only {
                        caret_quads.push(fill(cursor_bounds, theme::focus()));
                    } else if !focused {
                        let mut dim = theme::ash();
                        dim.a *= 0.45;
                        caret_quads.push(fill(
                            Bounds::new(point(cx_pos, y), size(px(1.0), px(lh))),
                            dim,
                        ));
                    }
                    if focused && !editor.ui.composition.is_empty() {
                        let clean = editor.ui.composition.replace(['\n', '\r'], " ");
                        let run = highlighted_run(
                            &base_run,
                            clean.len(),
                            HighlightStyle {
                                color: Some(theme::bone().into()),
                                background_color: Some(theme::panel_lift().into()),
                                underline: Some(UnderlineStyle {
                                    thickness: px(1.0),
                                    color: Some(theme::focus().into()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        );
                        composition = Some((
                            point(cx_pos, y),
                            window
                                .text_system()
                                .shape_line(clean.into(), font_size, &[run], None),
                        ));
                    }
                }

                if vrow.is_first {
                    let is_active = vrow.line_idx == head_line;
                    let num_shaped = cache
                        .line_numbers
                        .entry((vrow.line_idx, is_active))
                        .or_insert_with(|| {
                            let label = (vrow.line_idx + 1).to_string();
                            let mut run = plain_run(&base_run, label.len());
                            run.color = if is_active {
                                theme::bone()
                            } else {
                                theme::ash()
                            }
                            .into();
                            window
                                .text_system()
                                .shape_line(label.into(), font_size, &[run], None)
                        })
                        .clone();
                    let num_x = bounds.left() + px(gutter_w - GUTTER_RIGHT_PAD) - num_shaped.width;
                    line_numbers.push((
                        point(num_x, y + baseline - line_baseline(px(lh), &num_shaped)),
                        num_shaped,
                    ));
                }

                let origin = point(
                    text_bounds.left() - px(scroll_x),
                    y + baseline - line_baseline(px(lh), &shaped),
                );
                visible_rows.push(VisibleRowMetrics {
                    row_idx,
                    line_idx: vrow.line_idx,
                    byte_start: s_start,
                    byte_end: s_end,
                    line_slice: cached_slice,
                    orig_to_exp,
                    shaped,
                    origin,
                });
            }

            let mut gutter_quads = vec![fill(
                Bounds::new(bounds.origin, size(px(gutter_w), bounds.size.height)),
                theme::canvas(),
            )];
            for r in visible_rows.iter().filter(|r| r.line_idx == head_line) {
                let y = bounds.top() + px(TOP_PAD + r.row_idx as f32 * lh - scroll_y);
                gutter_quads.push(fill(
                    Bounds::new(point(bounds.left(), y), size(px(gutter_w - 1.0), px(lh))),
                    active_line_bg,
                ));
            }
            gutter_quads.push(fill(
                Bounds::new(
                    point(bounds.left() + px(gutter_w - 1.0), bounds.top()),
                    size(px(1.0), bounds.size.height),
                ),
                theme::edge_soft(),
            ));

            let mut scrollbar_quads = Vec::new();
            let v_scrollbar = (max_scroll_y > 0.5).then(|| {
                let track = Bounds::new(
                    point(bounds.right() - px(SCROLLBAR_SIZE), bounds.top()),
                    size(
                        px(SCROLLBAR_SIZE),
                        px((canvas_h - if needs_h_bar { SCROLLBAR_SIZE } else { 0.0 }).max(1.0)),
                    ),
                );
                layout_scrollbar(
                    true,
                    track,
                    text_h,
                    content_h + past_end,
                    scroll_y,
                    max_scroll_y,
                    editor.ui.scrollbar_drag.is_some_and(|d| d.vertical)
                        || editor.ui.hover_v_scrollbar,
                    &mut scrollbar_quads,
                )
            });
            let h_scrollbar = needs_h_bar.then(|| {
                let track = Bounds::new(
                    point(
                        bounds.left() + px(gutter_w),
                        bounds.bottom() - px(SCROLLBAR_SIZE),
                    ),
                    size(
                        px((canvas_w - gutter_w - SCROLLBAR_SIZE).max(1.0)),
                        px(SCROLLBAR_SIZE),
                    ),
                );
                let m = layout_scrollbar(
                    false,
                    track,
                    raw_text_w,
                    content_w,
                    scroll_x,
                    max_scroll_x,
                    editor.ui.scrollbar_drag.is_some_and(|d| !d.vertical)
                        || editor.ui.hover_h_scrollbar,
                    &mut scrollbar_quads,
                );
                scrollbar_quads.push(fill(
                    Bounds::new(
                        point(
                            bounds.right() - px(SCROLLBAR_SIZE),
                            bounds.bottom() - px(SCROLLBAR_SIZE),
                        ),
                        size(px(SCROLLBAR_SIZE), px(SCROLLBAR_SIZE)),
                    ),
                    theme::canvas(),
                ));
                m
            });

            PrepaintState {
                geometry: Some(EditorGeometry {
                    bounds,
                    text_bounds,
                    gutter_width: gutter_w,
                    line_height: lh,
                    char_width: cw,
                    tab_width,
                    max_scroll_y,
                    max_scroll_x,
                    visible_rows_count,
                    cursor_bounds,
                    v_scrollbar,
                    h_scrollbar,
                    visible_rows,
                }),
                text_quads,
                caret_quads,
                composition,
                gutter_quads,
                line_numbers,
                scrollbar_quads,
                baseline,
                clamped_scroll_x: scroll_x,
                clamped_scroll_y: scroll_y,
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
        let Some(geometry) = prepaint.geometry.take() else {
            return;
        };
        let focus_handle = self.editor.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );
        let text_clip = Bounds::new(
            point(bounds.left() + px(geometry.gutter_width), bounds.top()),
            size(
                (bounds.size.width - px(geometry.gutter_width)).max(px(0.0)),
                bounds.size.height,
            ),
        );
        let lh = px(geometry.line_height);

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, theme::canvas()));
            window.with_content_mask(Some(ContentMask { bounds: text_clip }), |window| {
                for q in prepaint.text_quads.drain(..) {
                    window.paint_quad(q);
                }
                for r in &geometry.visible_rows {
                    let _ = r.shaped.paint(r.origin, lh, window, cx);
                }
                for c in prepaint.caret_quads.drain(..) {
                    window.paint_quad(c);
                }
                if let Some((origin, comp)) = &prepaint.composition {
                    let pos = *origin + point(px(0.0), prepaint.baseline - line_baseline(lh, comp));
                    let _ = comp.paint_background(pos, lh, window, cx);
                    let _ = comp.paint(pos, lh, window, cx);
                }
            });
            for q in prepaint.gutter_quads.drain(..) {
                window.paint_quad(q);
            }
            for (origin, num) in &prepaint.line_numbers {
                let _ = num.paint(*origin, lh, window, cx);
            }
            for q in prepaint.scrollbar_quads.drain(..) {
                window.paint_quad(q);
            }
        });

        let (cx_scroll, cy_scroll) = (prepaint.clamped_scroll_x, prepaint.clamped_scroll_y);
        self.editor.update(cx, |e, _| {
            e.geometry = Some(geometry);
            e.ui.scroll_x = cx_scroll;
            e.ui.scroll_y = cy_scroll;
        });

        let ed = self.editor.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let u = &ed.read(cx).ui;
            if bounds.contains(&ev.position)
                || u.selecting.is_some()
                || u.scrollbar_drag.is_some()
                || u.hover_v_scrollbar
                || u.hover_h_scrollbar
                || u.hover_gutter
            {
                ed.update(cx, |e, cx| e.on_mouse_move(ev, window, cx));
            }
        });
        let ed = self.editor.clone();
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && {
                let u = &ed.read(cx).ui;
                u.selecting.is_some() || u.scrollbar_drag.is_some()
            } {
                ed.update(cx, |e, cx| e.on_mouse_up(ev, window, cx));
            }
        });
    }
}

fn plain_run(base: &TextRun, len: usize) -> TextRun {
    let mut run = base.clone();
    run.len = len;
    run
}

fn highlighted_run(base: &TextRun, len: usize, style: HighlightStyle) -> TextRun {
    let mut run = plain_run(base, len);
    if let Some(w) = style.font_weight {
        run.font.weight = w;
    }
    if let Some(s) = style.font_style {
        run.font.style = s;
    }
    if let Some(c) = style.color {
        run.color = run.color.blend(c);
    }
    if let Some(f) = style.fade_out {
        run.color.fade_out(f);
    }
    if let Some(bg) = style.background_color {
        run.background_color = Some(bg);
    }
    if let Some(u) = style.underline {
        run.underline = Some(u);
    }
    if let Some(st) = style.strikethrough {
        run.strikethrough = Some(st);
    }
    run
}

fn build_text_runs(
    expanded: &str,
    orig_to_exp: Option<&[usize]>,
    slice_range: Range<usize>,
    syntax_spans: &[(Range<usize>, HighlightStyle)],
    base_run: &TextRun,
) -> Vec<TextRun> {
    if expanded.is_empty() {
        return Vec::new();
    }
    if syntax_spans.is_empty() {
        return vec![plain_run(base_run, expanded.len())];
    }
    let (slice_len, mut runs, mut cur) = (
        slice_range.end - slice_range.start,
        Vec::with_capacity(syntax_spans.len() * 2 + 1),
        0usize,
    );
    for (span, style) in syntax_spans {
        if span.end <= slice_range.start {
            continue;
        }
        if span.start >= slice_range.end {
            break;
        }
        let s = map_orig_to_exp(
            orig_to_exp,
            span.start.saturating_sub(slice_range.start).min(slice_len),
        )
        .max(cur)
        .min(expanded.len());
        let e = map_orig_to_exp(
            orig_to_exp,
            span.end.saturating_sub(slice_range.start).min(slice_len),
        )
        .min(expanded.len());
        if e <= s {
            continue;
        }
        if s > cur {
            runs.push(plain_run(base_run, s - cur));
        }
        runs.push(highlighted_run(base_run, e - s, *style));
        cur = e;
    }
    if cur < expanded.len() {
        runs.push(plain_run(base_run, expanded.len() - cur));
    }
    runs
}
