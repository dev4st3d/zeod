//! Asynchronous syntax highlighting with optimistic edit shifting so typing
//! never stalls the UI thread or flashes uncolored text.

use std::ops::Range;

use gpui::HighlightStyle;
use gpui_component::highlighter::HighlightTheme;

use super::buffer::{EditDelta, clamp_char_boundary_ceil, clamp_char_boundary_floor};
use crate::syntax::DocumentHighlights;

const MAX_PENDING_EDITS: usize = 64;

pub(super) struct EditorSyntax {
    parsed: Option<DocumentHighlights>,
    pending_edits: Vec<EditDelta>,
    stale_overflow: bool,
}

impl EditorSyntax {
    pub(super) fn new() -> Self {
        Self {
            parsed: None,
            pending_edits: Vec::new(),
            stale_overflow: false,
        }
    }

    pub(super) fn clear(&mut self) {
        self.parsed = None;
        self.pending_edits.clear();
        self.stale_overflow = false;
    }

    pub(super) fn take_if_language(
        &mut self,
        language: &'static str,
    ) -> Option<DocumentHighlights> {
        self.parsed.take_if(|d| d.language() == language)
    }

    pub(super) fn record_delta(&mut self, delta: EditDelta) {
        if self.parsed.is_none() || delta.is_noop() {
            return;
        }
        if self.pending_edits.len() >= MAX_PENDING_EDITS {
            self.stale_overflow = true;
        } else {
            self.pending_edits.push(delta);
        }
    }

    pub(super) fn install(&mut self, parsed: DocumentHighlights, trailing_edits: Vec<EditDelta>) {
        self.parsed = Some(parsed);
        self.stale_overflow = trailing_edits.len() > MAX_PENDING_EDITS;
        self.pending_edits = if self.stale_overflow {
            Vec::new()
        } else {
            trailing_edits
        };
    }

    /// Document-absolute styled spans overlapping `doc_start..doc_end`,
    /// ascending and non-overlapping. Queried once per frame for cache misses.
    pub(super) fn range_styles(
        &self,
        doc_start: usize,
        doc_end: usize,
        theme: &HighlightTheme,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let Some(parsed) = self
            .parsed
            .as_ref()
            .filter(|_| doc_start < doc_end && !self.stale_overflow)
        else {
            return Vec::new();
        };
        if self.pending_edits.is_empty() {
            return parsed.styles(doc_start..doc_end, theme);
        }
        let old_start = map_backward(doc_start, &self.pending_edits).min(parsed.byte_len());
        let old_end = map_backward(doc_end, &self.pending_edits).min(parsed.byte_len());
        let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        for (span, style) in parsed.styles(old_start..old_end, theme) {
            let s = map_forward(span.start, &self.pending_edits, true)
                .max(doc_start)
                .max(out.last().map_or(0, |(prev, _)| prev.end));
            let e = map_forward(span.end, &self.pending_edits, false).min(doc_end);
            if s < e {
                out.push((s..e, style));
            }
        }
        out
    }

    /// Slice document-absolute `doc_styles` to UTF-8-aligned spans relative to `line_text`.
    pub(super) fn slice_line_styles(
        doc_styles: &[(Range<usize>, HighlightStyle)],
        line_start: usize,
        line_text: &str,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if line_text.is_empty() || doc_styles.is_empty() {
            return Vec::new();
        }
        let line_end = line_start + line_text.len();
        let first = doc_styles.partition_point(|(r, _)| r.end <= line_start);
        let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        for (span, style) in &doc_styles[first..] {
            if span.start >= line_end {
                break;
            }
            let s = clamp_char_boundary_floor(line_text, span.start.saturating_sub(line_start))
                .max(out.last().map_or(0, |(prev, _)| prev.end));
            let e = clamp_char_boundary_ceil(
                line_text,
                span.end.saturating_sub(line_start).min(line_text.len()),
            );
            if s < e {
                out.push((s..e, *style));
            }
        }
        out
    }
}

fn map_backward(mut offset: usize, edits: &[EditDelta]) -> usize {
    for edit in edits.iter().rev() {
        if offset > edit.start {
            offset = if offset >= edit.start + edit.new_len {
                offset - edit.new_len + edit.old_len
            } else {
                edit.start
            };
        }
    }
    offset
}

fn map_forward(mut offset: usize, edits: &[EditDelta], after: bool) -> usize {
    for edit in edits {
        if offset > edit.start {
            offset = if offset >= edit.start + edit.old_len {
                offset - edit.old_len + edit.new_len
            } else if after {
                edit.start + edit.new_len
            } else {
                edit.start
            };
        }
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optimistic_edit_shifting_keeps_tokens_aligned_before_reparse() {
        let mut syntax = EditorSyntax::new();
        syntax.install(
            DocumentHighlights::parse("fn main() {\n    let x = 42;\n}", "rust"),
            Vec::new(),
        );
        syntax.record_delta(EditDelta {
            start: 12,
            old_len: 0,
            new_len: 4,
            start_line: 1,
            old_end_line: 1,
            new_end_line: 1,
        });
        let edited = "        let x = 42;";
        let doc_styles =
            syntax.range_styles(12, 12 + edited.len(), &HighlightTheme::default_dark());
        let spans = EditorSyntax::slice_line_styles(&doc_styles, 12, edited);
        let let_span = spans
            .iter()
            .find(|(r, _)| &edited[r.clone()] == "let")
            .unwrap();
        let num_span = spans
            .iter()
            .find(|(r, _)| &edited[r.clone()] == "42")
            .unwrap();
        assert_ne!(let_span.1, num_span.1);
    }
}
