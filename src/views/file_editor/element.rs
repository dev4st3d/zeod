//! Custom virtualized GPUI code editor element with line-number gutter,
//! optional soft wrap, syntax highlighting, selections, bracket matching,
//! indent guides, IME composition, and interactive scrollbars.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, Element, ElementId, ElementInputHandler, Entity,
    GlobalElementId, HighlightStyle, InspectorElementId, IntoElement, LayoutId, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine, SharedString, Style, TextRun, TextStyle,
    UnderlineStyle, Window, fill, point, px, quad, relative, size,
};
use gpui_component::Theme;

use super::FileEditor;
use super::buffer::{
    TextBuffer, byte_for_visual_column, clamp_char_boundary_floor, expand_tabs,
    expanded_byte_to_original, map_orig_to_exp,
};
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
    wrap_version: Option<u64>,
    wrap_cols: usize,
    wrap_tab_width: usize,
    wrapped_rows: Vec<VisualRow>,
    line_first_row: Vec<usize>,
}

impl LayoutCache {
    pub(super) fn max_line_cols(&mut self, buffer: &TextBuffer, tab_width: usize) -> usize {
        let tab_width = tab_width.max(1);
        if self.version != Some(buffer.version()) || self.tab_width != tab_width {
            let mut max_cols = 0usize;
            for line in buffer.lines() {
                let cols = if line.contains('\t') {
                    super::buffer::visual_column(line, line.len(), tab_width)
                } else {
                    line.chars().count()
                };
                max_cols = max_cols.max(cols);
            }
            self.version = Some(buffer.version());
            self.tab_width = tab_width;
            self.max_line_cols = max_cols;
        }
        self.max_line_cols
    }

    pub(super) fn ensure_wrap(&mut self, buffer: &TextBuffer, wrap_cols: usize, tab_width: usize) {
        let wrap_cols = wrap_cols.max(8);
        let tab_width = tab_width.max(1);
        if self.wrap_version == Some(buffer.version())
            && self.wrap_cols == wrap_cols
            && self.wrap_tab_width == tab_width
            && !self.wrapped_rows.is_empty()
        {
            return;
        }
        self.wrapped_rows.clear();
        self.line_first_row.clear();
        self.line_first_row.reserve(buffer.line_count());

        for (line_idx, line) in buffer.lines().iter().enumerate() {
            self.line_first_row.push(self.wrapped_rows.len());
            if line.is_empty() {
                self.wrapped_rows.push(VisualRow {
                    line_idx,
                    byte_start: 0,
                    byte_end: 0,
                    is_first: true,
                });
                continue;
            }
            let mut start = 0usize;
            let mut is_first = true;
            while start < line.len() {
                let end = next_wrap_break(line, start, wrap_cols, tab_width);
                self.wrapped_rows.push(VisualRow {
                    line_idx,
                    byte_start: start,
                    byte_end: end,
                    is_first,
                });
                start = end;
                is_first = false;
            }
        }
        self.wrap_version = Some(buffer.version());
        self.wrap_cols = wrap_cols;
        self.wrap_tab_width = tab_width;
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
                byte_end: buffer.line(line_idx).len(),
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

fn next_wrap_break(line: &str, start: usize, max_cols: usize, tab_width: usize) -> usize {
    let mut col = 0usize;
    let mut last_space_end: Option<usize> = None;
    let mut last_end = start;
    for (rel_idx, ch) in line[start..].char_indices() {
        let byte_idx = start + rel_idx;
        let next_byte = byte_idx + ch.len_utf8();
        let width = if ch == '\t' {
            tab_width - (col % tab_width)
        } else {
            1
        };
        if col + width > max_cols && last_end > start {
            if let Some(space_break) = last_space_end
                && space_break > start
            {
                return space_break;
            }
            return last_end;
        }
        col += width;
        last_end = next_byte;
        if (ch == ' ' || ch == '\t') && col >= max_cols / 2 {
            last_space_end = Some(next_byte);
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
    line_slice: SharedString,
    orig_to_exp: Option<Arc<[usize]>>,
    shaped: ShapedLine,
}

/// Per-editor shaping, syntax-row, line-number, and bracket cache.
/// Eliminates re-querying tree-sitter and re-shaping lines on cursor blinks,
/// selection moves, and unchanged scroll rows.
#[derive(Default)]
pub(super) struct EditorRenderCache {
    font_key: Option<FontKey>,
    char_width: f32,
    line_height: f32,
    baseline: Pixels,
    code_key: Option<(u64, u64, theme::Appearance, usize, usize)>,
    code_rows: HashMap<usize, CachedCodeRow>,
    line_num_appearance: Option<theme::Appearance>,
    line_numbers: HashMap<(usize, bool), ShapedLine>,
    bracket_key: Option<(u64, usize)>,
    matching_bracket: Option<(usize, usize)>,
}

pub(super) struct VisibleRowMetrics {
    pub(super) row_idx: usize,
    pub(super) line_idx: usize,
    pub(super) byte_start: usize,
    pub(super) byte_end: usize,
    pub(super) line_slice: SharedString,
    pub(super) orig_to_exp: Option<Arc<[usize]>>,
    pub(super) shaped: ShapedLine,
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
    pub(super) max_scroll_y: f32,
    pub(super) max_scroll_x: f32,
    pub(super) visible_rows_count: usize,
    pub(super) cursor_bounds: Bounds<Pixels>,
    pub(super) v_scrollbar: Option<ScrollbarMetrics>,
    pub(super) h_scrollbar: Option<ScrollbarMetrics>,
    pub(super) visible_rows: Vec<VisibleRowMetrics>,
}

impl EditorGeometry {
    pub(super) fn byte_at_point(
        &self,
        pos: Point<Pixels>,
        buffer: &TextBuffer,
        scroll_x: f32,
        scroll_y: f32,
        soft_wrap: bool,
        layout: &LayoutCache,
    ) -> usize {
        let rel_y = f32::from(pos.y - self.bounds.top()) - TOP_PAD + scroll_y;
        let total_rows = layout.total_rows(buffer, soft_wrap);
        let row_idx = if rel_y < 0.0 {
            0
        } else {
            ((rel_y / self.line_height).floor() as usize).min(total_rows.saturating_sub(1))
        };

        if let Some(metrics) = self.visible_rows.iter().find(|r| r.row_idx == row_idx) {
            let local_x = (pos.x - self.text_bounds.left() + px(scroll_x)).max(px(0.0));
            let exp_idx = metrics.shaped.closest_index_for_x(local_x);
            let orig_rel = expanded_byte_to_original(
                &metrics.line_slice,
                metrics.orig_to_exp.as_deref(),
                exp_idx,
            );
            let col = (metrics.byte_start + orig_rel).min(metrics.byte_end);
            return buffer.line_start_byte(metrics.line_idx) + col;
        }

        let row = layout.row(buffer, soft_wrap, row_idx);
        let line_slice = &buffer.line(row.line_idx)[row.byte_start..row.byte_end];
        let local_x = (f32::from(pos.x - self.text_bounds.left()) + scroll_x).max(0.0);
        let col_chars = (local_x / self.char_width.max(1.0)).round() as usize;
        let rel_byte = byte_for_visual_column(line_slice, col_chars, 4);
        buffer.line_start_byte(row.line_idx) + row.byte_start + rel_byte
    }

    pub(super) fn line_at_y(
        &self,
        y: Pixels,
        buffer: &TextBuffer,
        scroll_y: f32,
        soft_wrap: bool,
        layout: &LayoutCache,
    ) -> usize {
        let rel_y = f32::from(y - self.bounds.top()) - TOP_PAD + scroll_y;
        let total_rows = layout.total_rows(buffer, soft_wrap);
        let row_idx = if rel_y < 0.0 {
            0
        } else {
            ((rel_y / self.line_height).floor() as usize).min(total_rows.saturating_sub(1))
        };
        layout.row(buffer, soft_wrap, row_idx).line_idx
    }

    pub(super) fn is_in_gutter(&self, pos: Point<Pixels>) -> bool {
        pos.x >= self.bounds.left() && pos.x < self.bounds.left() + px(self.gutter_width)
    }
}

struct PaintedLine {
    origin: Point<Pixels>,
    shaped: ShapedLine,
}

pub(super) struct PrepaintState {
    geometry: Option<EditorGeometry>,
    text_quads: Vec<PaintQuad>,
    code_rows: Vec<PaintedLine>,
    caret_quads: Vec<PaintQuad>,
    composition: Option<(Point<Pixels>, ShapedLine)>,
    gutter_quads: Vec<PaintQuad>,
    line_numbers: Vec<PaintedLine>,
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
        let font_family = font.family.clone();
        let rem_size = window.rem_size();
        let font_size = theme::text_size(font.size).to_pixels(rem_size);
        let font_line_height_px = font.line_height_px();
        let font_key = FontKey {
            family: font_family.clone(),
            size_bits: font.size.to_bits(),
            line_height_bits: font.line_height.to_bits(),
            rem_bits: f32::from(rem_size).to_bits(),
        };
        let default_style = TextStyle {
            color: theme::bone().into(),
            font_family: font_family.clone(),
            font_size: font_size.into(),
            ..TextStyle::default()
        };
        let appearance = theme::appearance();
        let highlight_theme = cx.try_global::<Theme>().map(|t| t.highlight_theme.clone());

        let (
            char_width,
            line_height,
            baseline,
            digits,
            soft_wrap,
            tab_width,
            focused,
            cursor_visible,
            head_line,
            head_col,
            selection,
            matching_bracket,
            scroll_x_in,
            scroll_y_in,
            hover_v,
            hover_h,
            dragging_v,
            dragging_h,
            composition_text,
            active_match,
            syntax_gen,
            buf_version,
        ) = self.editor.update(cx, |editor, _| {
            let cache = &mut editor.render_cache;
            if cache.font_key.as_ref() != Some(&font_key) {
                let metrics = window.text_system().shape_line(
                    "0".into(),
                    font_size,
                    &[default_style.to_run(1)],
                    None,
                );
                cache.char_width = f32::from(metrics.width).max(4.0);
                cache.line_height = font_line_height_px
                    .max(f32::from(metrics.ascent + metrics.descent).ceil() + 2.0)
                    .max(12.0);
                cache.baseline = (px(cache.line_height) + metrics.ascent - metrics.descent) / 2.0;
                cache.font_key = Some(font_key);
                cache.code_rows.clear();
                cache.line_numbers.clear();
            }
            if cache.line_num_appearance != Some(appearance) {
                cache.line_num_appearance = Some(appearance);
                cache.line_numbers.clear();
            }
            let buf_version = editor.doc.buffer.version();
            let bracket_key = (buf_version, editor.doc.selection.head);
            if cache.bracket_key != Some(bracket_key) {
                cache.matching_bracket = editor
                    .doc
                    .buffer
                    .matching_bracket(editor.doc.selection.head);
                cache.bracket_key = Some(bracket_key);
            }

            let line_count = editor.doc.buffer.line_count().max(1);
            let digits = ((line_count as f64).log10().floor() as usize + 1).max(3);
            let focused = editor.focus_handle.is_focused(window);
            let (head_line, head_col) = editor
                .doc
                .buffer
                .byte_to_line_col(editor.doc.selection.head);
            (
                cache.char_width,
                cache.line_height,
                cache.baseline,
                digits,
                editor.soft_wrap,
                editor.doc.indent.width.max(1),
                focused,
                editor.cursor_visible,
                head_line,
                head_col,
                editor.doc.selection,
                cache.matching_bracket,
                editor.scroll_x,
                editor.scroll_y,
                editor.hover_v_scrollbar,
                editor.hover_h_scrollbar,
                editor.v_scrollbar_drag.is_some(),
                editor.h_scrollbar_drag.is_some(),
                editor.composition.clone(),
                editor.search.active_match,
                editor.syntax_installed_generation,
                buf_version,
            )
        });
        let active_line = head_line;

        let gutter_width = (GUTTER_LEFT_PAD + digits as f32 * char_width + GUTTER_RIGHT_PAD).ceil();
        let canvas_w = f32::from(bounds.size.width).max(1.0);
        let canvas_h = f32::from(bounds.size.height).max(1.0);
        let raw_text_w = (canvas_w - gutter_width - TEXT_LEFT_PAD - SCROLLBAR_SIZE).max(32.0);
        let wrap_cols = if soft_wrap {
            (raw_text_w / char_width).floor().max(8.0) as usize
        } else {
            0
        };

        // Update cached line-width (only when unwrapped) / soft-wrap layout and validate row cache.
        let (total_rows, max_line_cols, head_row) = self.editor.update(cx, |editor, _| {
            let max_cols = if soft_wrap {
                editor
                    .layout
                    .ensure_wrap(&editor.doc.buffer, wrap_cols, tab_width);
                0
            } else {
                editor.layout.max_line_cols(&editor.doc.buffer, tab_width)
            };
            let code_key = (buf_version, syntax_gen, appearance, tab_width, wrap_cols);
            if editor.render_cache.code_key != Some(code_key) {
                editor.render_cache.code_rows.clear();
                editor.render_cache.code_key = Some(code_key);
            }
            let head_row = editor
                .layout
                .row_for_line_col(soft_wrap, head_line, head_col);
            (
                editor.layout.total_rows(&editor.doc.buffer, soft_wrap),
                max_cols,
                head_row,
            )
        });

        let content_width = if soft_wrap {
            raw_text_w
        } else {
            (max_line_cols as f32 + 4.0) * char_width
        };
        let needs_h_bar = !soft_wrap && content_width > raw_text_w + 1.0;
        let text_h =
            (canvas_h - TOP_PAD - if needs_h_bar { SCROLLBAR_SIZE } else { 0.0 }).max(line_height);
        let content_height = total_rows as f32 * line_height;
        // Half-viewport scroll-past-end so the last lines sit comfortably above the bottom bar.
        let past_end = if total_rows > 1 {
            (text_h * 0.5).floor()
        } else {
            0.0
        };
        let max_scroll_y = (content_height + past_end - text_h).max(0.0);
        let max_scroll_x = if soft_wrap {
            0.0
        } else {
            (content_width - raw_text_w).max(0.0)
        };
        let scroll_y = scroll_y_in.clamp(0.0, max_scroll_y);
        let scroll_x = scroll_x_in.clamp(0.0, max_scroll_x);

        let text_bounds = Bounds::new(
            point(
                bounds.left() + px(gutter_width + TEXT_LEFT_PAD),
                bounds.top(),
            ),
            size(
                px((canvas_w - gutter_width - TEXT_LEFT_PAD - SCROLLBAR_SIZE).max(1.0)),
                px((canvas_h - if needs_h_bar { SCROLLBAR_SIZE } else { 0.0 }).max(1.0)),
            ),
        );

        // Include TOP_PAD in first_row so the top partially-visible line never pops out early.
        let first_row = ((scroll_y - TOP_PAD) / line_height).floor().max(0.0) as usize;
        let visible_rows_count = (text_h / line_height).ceil().max(1.0) as usize;
        let end_row = (first_row + visible_rows_count + 2).min(total_rows);

        let mut text_quads = Vec::new();
        let mut code_rows = Vec::with_capacity(end_row.saturating_sub(first_row));
        let mut line_numbers = Vec::with_capacity(end_row.saturating_sub(first_row));
        let mut visible_rows = Vec::with_capacity(end_row.saturating_sub(first_row));
        let mut caret_quads = Vec::new();
        let mut cursor_bounds = Bounds::new(
            point(text_bounds.left(), bounds.top() + px(TOP_PAD)),
            size(px(2.0), px(line_height)),
        );
        let mut composition: Option<(Point<Pixels>, ShapedLine)> = None;

        let active_line_bg = theme::floor();
        let selection_bg = theme::selection();
        let mut indent_guide_color = theme::edge_soft();
        indent_guide_color.a *= 0.45;
        let mut search_bg = theme::modified();
        search_bg.a *= 0.22;
        let mut active_search_bg = theme::modified();
        active_search_bg.a *= 0.40;
        let active_search_border = theme::modified();
        let mut bracket_border = theme::edge_hard();
        bracket_border.a *= 0.60;
        let bracket_bg = theme::panel_hover();

        let sel_start = selection.start();
        let sel_end = selection.end();

        self.editor.update(cx, |editor, _| {
            let buffer = &editor.doc.buffer;
            let search_matches = &editor.search.matches;
            let read_only = editor.is_read_only();

            // Keep cache memory bounded when scrolling through huge files.
            if editor.render_cache.code_rows.len() > 512 {
                editor.render_cache.code_rows.clear();
            }
            if editor.render_cache.line_numbers.len() > 512 {
                editor.render_cache.line_numbers.clear();
            }

            let mut cached_line_idx = usize::MAX;
            let mut cached_line_doc_start = 0usize;

            for row_idx in first_row..end_row {
                let vrow = editor.layout.row(buffer, soft_wrap, row_idx);
                let y = bounds.top() + px(TOP_PAD + row_idx as f32 * line_height - scroll_y);
                let line_full = buffer.line(vrow.line_idx);
                let line_doc_start = if vrow.line_idx == cached_line_idx {
                    cached_line_doc_start
                } else if cached_line_idx != usize::MAX && vrow.line_idx == cached_line_idx + 1 {
                    cached_line_doc_start += buffer.line(cached_line_idx).len() + 1;
                    cached_line_idx = vrow.line_idx;
                    cached_line_doc_start
                } else {
                    cached_line_idx = vrow.line_idx;
                    cached_line_doc_start = buffer.line_start_byte(vrow.line_idx);
                    cached_line_doc_start
                };
                let slice_start = vrow.byte_start.min(line_full.len());
                let slice_end = vrow.byte_end.min(line_full.len());
                let line_slice = &line_full[slice_start..slice_end];

                // Active line band across the entire text region.
                if vrow.line_idx == active_line {
                    text_quads.push(fill(
                        Bounds::new(
                            point(bounds.left() + px(gutter_width), y),
                            size(px((canvas_w - gutter_width).max(1.0)), px(line_height)),
                        ),
                        active_line_bg,
                    ));
                }

                // Indent guides on leading whitespace of the first visual row of a line.
                if vrow.is_first && !line_slice.is_empty() {
                    let leading_cols = leading_indent_columns(line_full, tab_width);
                    let mut stop = tab_width;
                    while stop <= leading_cols && line_full.len() > leading_cols {
                        let gx = text_bounds.left()
                            + px((stop - tab_width) as f32 * char_width - scroll_x);
                        if gx >= text_bounds.left() && gx < bounds.right() {
                            text_quads.push(fill(
                                Bounds::new(point(gx, y), size(px(1.0), px(line_height))),
                                indent_guide_color,
                            ));
                        }
                        stop += tab_width;
                    }
                }

                // Reuse cached shaped code row (zero tree-sitter query / shaping on hits).
                let cached = editor
                    .render_cache
                    .code_rows
                    .entry(row_idx)
                    .or_insert_with(|| {
                        let (expanded, orig_to_exp) = expand_tabs(line_slice, tab_width);
                        let runs = if expanded.is_empty() {
                            Vec::new()
                        } else {
                            let syntax_spans =
                                highlight_theme.as_ref().map_or_else(Vec::new, |ht| {
                                    editor.syntax.line_styles(line_doc_start, line_full, ht)
                                });
                            build_text_runs(
                                &expanded,
                                orig_to_exp.as_deref(),
                                slice_start..slice_end,
                                &syntax_spans,
                                &default_style,
                            )
                        };
                        let shaped = if expanded.is_empty() {
                            window
                                .text_system()
                                .shape_line("".into(), font_size, &[], None)
                        } else {
                            window.text_system().shape_line(
                                expanded.into_owned().into(),
                                font_size,
                                &runs,
                                None,
                            )
                        };
                        CachedCodeRow {
                            line_slice: SharedString::from(line_slice.to_owned()),
                            orig_to_exp: orig_to_exp.map(Arc::from),
                            shaped,
                        }
                    });
                let shaped = cached.shaped.clone();
                let orig_to_exp = cached.orig_to_exp.clone();
                let cached_slice = cached.line_slice.clone();

                let row_doc_start = line_doc_start + slice_start;
                let row_doc_end = line_doc_start + slice_end;
                let row_has_newline =
                    slice_end == line_full.len() && vrow.line_idx + 1 < buffer.line_count();

                // Search match highlights overlapping this row.
                if !search_matches.is_empty() {
                    let first_m = search_matches.partition_point(|m| m.end <= row_doc_start);
                    for (offset, m) in search_matches[first_m..].iter().enumerate() {
                        if m.start >= row_doc_end {
                            break;
                        }
                        let match_idx = first_m + offset;
                        let s_rel = clamp_char_boundary_floor(
                            line_slice,
                            m.start.saturating_sub(row_doc_start),
                        );
                        let e_rel = clamp_char_boundary_floor(
                            line_slice,
                            m.end.saturating_sub(row_doc_start).min(line_slice.len()),
                        );
                        if s_rel < e_rel {
                            let x0 = text_bounds.left()
                                + shaped
                                    .x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), s_rel))
                                - px(scroll_x);
                            let x1 = text_bounds.left()
                                + shaped
                                    .x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), e_rel))
                                - px(scroll_x);
                            let rect = Bounds::new(
                                point(x0, y),
                                size((x1 - x0).max(px(2.0)), px(line_height)),
                            );
                            let is_active = active_match == Some(match_idx);
                            if is_active {
                                text_quads.push(quad(
                                    rect,
                                    px(0.0),
                                    active_search_bg,
                                    px(1.0),
                                    active_search_border,
                                    gpui::BorderStyle::Solid,
                                ));
                            } else {
                                text_quads.push(fill(rect, search_bg));
                            }
                        }
                    }
                }

                // Selection rectangle overlapping this row.
                if sel_start < sel_end {
                    let row_sel_end_limit = row_doc_end + usize::from(row_has_newline);
                    if sel_end > row_doc_start && sel_start < row_sel_end_limit {
                        let s_rel = clamp_char_boundary_floor(
                            line_slice,
                            sel_start.saturating_sub(row_doc_start),
                        );
                        let e_rel = clamp_char_boundary_floor(
                            line_slice,
                            sel_end.saturating_sub(row_doc_start).min(line_slice.len()),
                        );
                        let x0 = text_bounds.left()
                            + shaped.x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), s_rel))
                            - px(scroll_x);
                        let mut x1 = text_bounds.left()
                            + shaped.x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), e_rel))
                            - px(scroll_x);
                        if sel_end > row_doc_end && row_has_newline {
                            x1 += px(char_width * 0.65);
                        }
                        if x1 > x0 {
                            text_quads.push(fill(
                                Bounds::new(point(x0, y), size(x1 - x0, px(line_height))),
                                selection_bg,
                            ));
                        }
                    }
                }

                // Matching bracket highlight boxes.
                if let Some((b0, b1)) = matching_bracket {
                    for b in [b0, b1] {
                        if b >= row_doc_start && b < row_doc_end {
                            let s_rel = b - row_doc_start;
                            let ch_len =
                                line_slice[s_rel..].chars().next().map_or(1, char::len_utf8);
                            let e_rel = (s_rel + ch_len).min(line_slice.len());
                            let x0 = text_bounds.left()
                                + shaped
                                    .x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), s_rel))
                                - px(scroll_x);
                            let x1 = text_bounds.left()
                                + shaped
                                    .x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), e_rel))
                                - px(scroll_x);
                            let rect = Bounds::new(
                                point(x0, y),
                                size((x1 - x0).max(px(char_width)), px(line_height)),
                            );
                            text_quads.push(quad(
                                rect,
                                px(0.0),
                                bracket_bg,
                                px(1.0),
                                bracket_border,
                                gpui::BorderStyle::Solid,
                            ));
                        }
                    }
                }

                // Caret + IME composition on the cursor's visual row.
                if row_idx == head_row {
                    let rel_col = clamp_char_boundary_floor(
                        line_slice,
                        head_col.saturating_sub(slice_start).min(line_slice.len()),
                    );
                    let cx_pos = text_bounds.left()
                        + shaped.x_for_index(map_orig_to_exp(orig_to_exp.as_deref(), rel_col))
                        - px(scroll_x);
                    cursor_bounds = Bounds::new(point(cx_pos, y), size(px(2.0), px(line_height)));
                    if focused && cursor_visible && !read_only {
                        caret_quads.push(fill(cursor_bounds, theme::focus()));
                    } else if !focused {
                        let mut dim_caret = theme::ash();
                        dim_caret.a *= 0.45;
                        caret_quads.push(fill(
                            Bounds::new(point(cx_pos, y), size(px(1.0), px(line_height))),
                            dim_caret,
                        ));
                    }

                    if focused && !composition_text.is_empty() {
                        let clean = composition_text.replace(['\n', '\r'], " ");
                        let comp_style = default_style.clone().highlight(HighlightStyle {
                            color: Some(theme::bone().into()),
                            background_color: Some(theme::panel_lift().into()),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.0),
                                color: Some(theme::focus().into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        let comp_shaped = window.text_system().shape_line(
                            clean.clone().into(),
                            font_size,
                            &[comp_style.to_run(clean.len())],
                            None,
                        );
                        composition = Some((point(cx_pos, y), comp_shaped));
                    }
                }

                // Line number in gutter (cached per (line_idx, is_active)).
                if vrow.is_first {
                    let is_active = vrow.line_idx == active_line;
                    let num_shaped = editor
                        .render_cache
                        .line_numbers
                        .entry((vrow.line_idx, is_active))
                        .or_insert_with(|| {
                            let label = (vrow.line_idx + 1).to_string();
                            let color = if is_active {
                                theme::bone()
                            } else {
                                theme::ash()
                            };
                            let num_style = TextStyle {
                                color: color.into(),
                                font_family: font_family.clone(),
                                font_size: font_size.into(),
                                ..TextStyle::default()
                            };
                            window.text_system().shape_line(
                                label.clone().into(),
                                font_size,
                                &[num_style.to_run(label.len())],
                                None,
                            )
                        })
                        .clone();
                    let num_x =
                        bounds.left() + px(gutter_width - GUTTER_RIGHT_PAD) - num_shaped.width;
                    let num_baseline =
                        (px(line_height) + num_shaped.ascent - num_shaped.descent) / 2.0;
                    line_numbers.push(PaintedLine {
                        origin: point(num_x, y + baseline - num_baseline),
                        shaped: num_shaped,
                    });
                }

                let row_baseline = (px(line_height) + shaped.ascent - shaped.descent) / 2.0;
                code_rows.push(PaintedLine {
                    origin: point(
                        text_bounds.left() - px(scroll_x),
                        y + baseline - row_baseline,
                    ),
                    shaped: shaped.clone(),
                });

                visible_rows.push(VisibleRowMetrics {
                    row_idx,
                    line_idx: vrow.line_idx,
                    byte_start: slice_start,
                    byte_end: slice_end,
                    line_slice: cached_slice,
                    orig_to_exp,
                    shaped,
                });
            }
        });

        // Gutter background & divider (painted above text mask so horizontal scroll clips cleanly).
        let mut gutter_quads = vec![fill(
            Bounds::new(bounds.origin, size(px(gutter_width), bounds.size.height)),
            theme::canvas(),
        )];
        // Active line tint covers every wrapped visual row of the active line.
        for active_row in visible_rows.iter().filter(|r| r.line_idx == active_line) {
            let y = bounds.top() + px(TOP_PAD + active_row.row_idx as f32 * line_height - scroll_y);
            gutter_quads.push(fill(
                Bounds::new(
                    point(bounds.left(), y),
                    size(px(gutter_width - 1.0), px(line_height)),
                ),
                active_line_bg,
            ));
        }
        gutter_quads.push(fill(
            Bounds::new(
                point(bounds.left() + px(gutter_width - 1.0), bounds.top()),
                size(px(1.0), bounds.size.height),
            ),
            theme::edge_soft(),
        ));

        // Custom crisp scrollbars (vertical + horizontal); clamp min thumb safely on tiny panes.
        let mut scrollbar_quads = Vec::new();
        let v_scrollbar = if max_scroll_y > 0.5 {
            let track_h = (canvas_h - if needs_h_bar { SCROLLBAR_SIZE } else { 0.0 }).max(1.0);
            let track = Bounds::new(
                point(bounds.right() - px(SCROLLBAR_SIZE), bounds.top()),
                size(px(SCROLLBAR_SIZE), px(track_h)),
            );
            let total_h = content_height + past_end;
            let min_thumb = MIN_THUMB_LEN.min(track_h);
            let thumb_h = ((text_h / total_h.max(1.0)) * track_h).clamp(min_thumb, track_h);
            let travel = (track_h - thumb_h).max(0.0);
            let thumb_y = if max_scroll_y > 0.0 {
                (scroll_y / max_scroll_y) * travel
            } else {
                0.0
            };
            let pad = (SCROLLBAR_SIZE - SCROLLBAR_THUMB_THICKNESS) * 0.5;
            let thumb = Bounds::new(
                point(track.left() + px(pad), track.top() + px(thumb_y)),
                size(px(SCROLLBAR_THUMB_THICKNESS), px(thumb_h)),
            );
            let thumb_color = if dragging_v || hover_v {
                theme::ash()
            } else {
                theme::edge()
            };
            scrollbar_quads.push(fill(track, theme::canvas()));
            scrollbar_quads.push(fill(thumb, thumb_color));
            Some(ScrollbarMetrics {
                track,
                thumb,
                max_scroll: max_scroll_y,
            })
        } else {
            None
        };

        let h_scrollbar = if needs_h_bar {
            let track_x = bounds.left() + px(gutter_width);
            let track_w = (canvas_w - gutter_width - SCROLLBAR_SIZE).max(1.0);
            let track = Bounds::new(
                point(track_x, bounds.bottom() - px(SCROLLBAR_SIZE)),
                size(px(track_w), px(SCROLLBAR_SIZE)),
            );
            let min_thumb = MIN_THUMB_LEN.min(track_w);
            let thumb_w =
                ((raw_text_w / content_width.max(1.0)) * track_w).clamp(min_thumb, track_w);
            let travel = (track_w - thumb_w).max(0.0);
            let thumb_x = if max_scroll_x > 0.0 {
                (scroll_x / max_scroll_x) * travel
            } else {
                0.0
            };
            let pad = (SCROLLBAR_SIZE - SCROLLBAR_THUMB_THICKNESS) * 0.5;
            let thumb = Bounds::new(
                point(track.left() + px(thumb_x), track.top() + px(pad)),
                size(px(thumb_w), px(SCROLLBAR_THUMB_THICKNESS)),
            );
            let thumb_color = if dragging_h || hover_h {
                theme::ash()
            } else {
                theme::edge()
            };
            scrollbar_quads.push(fill(track, theme::canvas()));
            scrollbar_quads.push(fill(thumb, thumb_color));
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
            Some(ScrollbarMetrics {
                track,
                thumb,
                max_scroll: max_scroll_x,
            })
        } else {
            None
        };

        let geometry = EditorGeometry {
            bounds,
            text_bounds,
            gutter_width,
            line_height,
            char_width,
            max_scroll_y,
            max_scroll_x,
            visible_rows_count,
            cursor_bounds,
            v_scrollbar,
            h_scrollbar,
            visible_rows,
        };

        PrepaintState {
            geometry: Some(geometry),
            text_quads,
            code_rows,
            caret_quads,
            composition,
            gutter_quads,
            line_numbers,
            scrollbar_quads,
            baseline,
            clamped_scroll_x: scroll_x,
            clamped_scroll_y: scroll_y,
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

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, theme::canvas()));

            // Text area: highlights, selections, shaped lines, caret, IME.
            window.with_content_mask(Some(ContentMask { bounds: text_clip }), |window| {
                for quad in prepaint.text_quads.drain(..) {
                    window.paint_quad(quad);
                }
                let line_height = px(geometry.line_height);
                for row in &prepaint.code_rows {
                    let _ = row.shaped.paint(row.origin, line_height, window, cx);
                }
                for caret in prepaint.caret_quads.drain(..) {
                    window.paint_quad(caret);
                }
                if let Some((origin, comp_line)) = &prepaint.composition {
                    let comp_base = (line_height + comp_line.ascent - comp_line.descent) / 2.0;
                    let draw_origin = *origin + point(px(0.0), prepaint.baseline - comp_base);
                    let _ = comp_line.paint_background(draw_origin, line_height, window, cx);
                    let _ = comp_line.paint(draw_origin, line_height, window, cx);
                }
            });

            // Gutter: painted after text so horizontal scroll never overlaps line numbers.
            for quad in prepaint.gutter_quads.drain(..) {
                window.paint_quad(quad);
            }
            let line_height = px(geometry.line_height);
            for num in &prepaint.line_numbers {
                let _ = num.shaped.paint(num.origin, line_height, window, cx);
            }

            // Scrollbars.
            for quad in prepaint.scrollbar_quads.drain(..) {
                window.paint_quad(quad);
            }
        });

        let clamped_x = prepaint.clamped_scroll_x;
        let clamped_y = prepaint.clamped_scroll_y;
        self.editor.update(cx, |editor, _| {
            editor.geometry = Some(geometry);
            editor.scroll_x = clamped_x;
            editor.scroll_y = clamped_y;
        });

        let editor = self.editor.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let view = editor.read(cx);
            let active_drag = view.selecting.is_some()
                || view.v_scrollbar_drag.is_some()
                || view.h_scrollbar_drag.is_some();
            if bounds.contains(&event.position)
                || active_drag
                || view.hover_v_scrollbar
                || view.hover_h_scrollbar
                || view.hover_gutter
            {
                editor.update(cx, |editor, cx| editor.on_mouse_move(event, window, cx));
            }
        });

        let editor = self.editor.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let view = editor.read(cx);
            if view.selecting.is_some()
                || view.v_scrollbar_drag.is_some()
                || view.h_scrollbar_drag.is_some()
            {
                editor.update(cx, |editor, cx| editor.on_mouse_up(event, window, cx));
            }
        });
    }
}

fn leading_indent_columns(line: &str, tab_width: usize) -> usize {
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += tab_width - (cols % tab_width),
            _ => break,
        }
    }
    cols
}

fn build_text_runs(
    expanded: &str,
    orig_to_exp: Option<&[usize]>,
    slice_range: Range<usize>,
    syntax_spans: &[(Range<usize>, HighlightStyle)],
    default_style: &TextStyle,
) -> Vec<TextRun> {
    if expanded.is_empty() {
        return Vec::new();
    }
    if syntax_spans.is_empty() {
        return vec![default_style.to_run(expanded.len())];
    }
    let slice_len = slice_range.end - slice_range.start;
    let mut runs = Vec::with_capacity(syntax_spans.len() * 2 + 1);
    let mut cursor = 0usize;
    for (span, style) in syntax_spans {
        if span.end <= slice_range.start {
            continue;
        }
        if span.start >= slice_range.end {
            break;
        }
        let s_orig = span.start.saturating_sub(slice_range.start).min(slice_len);
        let e_orig = span.end.saturating_sub(slice_range.start).min(slice_len);
        let s_exp = map_orig_to_exp(orig_to_exp, s_orig)
            .max(cursor)
            .min(expanded.len());
        let e_exp = map_orig_to_exp(orig_to_exp, e_orig).min(expanded.len());
        if e_exp <= s_exp {
            continue;
        }
        if s_exp > cursor {
            runs.push(default_style.to_run(s_exp - cursor));
        }
        runs.push(
            default_style
                .clone()
                .highlight(*style)
                .to_run(e_exp - s_exp),
        );
        cursor = e_exp;
    }
    if cursor < expanded.len() {
        runs.push(default_style.to_run(expanded.len() - cursor));
    }
    runs
}
