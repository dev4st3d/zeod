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

    pub(super) fn record_delta(&mut self, delta: EditDelta) {
        if self.parsed.is_none() || (delta.old_len == 0 && delta.new_len == 0) {
            return;
        }
        if self.pending_edits.len() >= MAX_PENDING_EDITS {
            self.stale_overflow = true;
            return;
        }
        self.pending_edits.push(delta);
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

    /// Return styled byte ranges relative to `line_text` (at `line_start` in the
    /// current buffer), safely clamped to UTF-8 char boundaries and non-overlapping.
    pub(super) fn line_styles(
        &self,
        line_start: usize,
        line_text: &str,
        theme: &HighlightTheme,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if line_text.is_empty() || self.stale_overflow {
            return Vec::new();
        }
        let Some(parsed) = &self.parsed else {
            return Vec::new();
        };
        let line_end = line_start + line_text.len();
        if self.pending_edits.is_empty() {
            return parsed
                .styles(line_start..line_end, theme)
                .into_iter()
                .filter_map(|(span, style)| {
                    let s =
                        clamp_char_boundary_floor(line_text, span.start.saturating_sub(line_start));
                    let e =
                        clamp_char_boundary_ceil(line_text, span.end.saturating_sub(line_start));
                    (s < e).then_some((s..e, style))
                })
                .collect();
        }

        let old_start = map_backward(line_start, &self.pending_edits).min(parsed.byte_len());
        let old_end = map_backward(line_end, &self.pending_edits).min(parsed.byte_len());
        if old_start >= old_end {
            return Vec::new();
        }
        let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        for (span, style) in parsed.styles(old_start..old_end, theme) {
            let new_start = map_forward_start(span.start, &self.pending_edits);
            let new_end = map_forward_end(span.end, &self.pending_edits);
            if new_end <= line_start || new_start >= line_end || new_start >= new_end {
                continue;
            }
            let rel_start =
                clamp_char_boundary_floor(line_text, new_start.saturating_sub(line_start));
            let rel_end = clamp_char_boundary_ceil(
                line_text,
                new_end.saturating_sub(line_start).min(line_text.len()),
            );
            let min_start = out.last().map_or(0, |(prev, _)| prev.end);
            let rel_start = rel_start.max(min_start);
            if rel_start < rel_end {
                out.push((rel_start..rel_end, style));
            }
        }
        out
    }
}

fn map_backward(mut offset: usize, edits: &[EditDelta]) -> usize {
    for edit in edits.iter().rev() {
        if offset <= edit.start {
            continue;
        }
        let new_end = edit.start + edit.new_len;
        if offset >= new_end {
            offset = offset - edit.new_len + edit.old_len;
        } else {
            offset = edit.start;
        }
    }
    offset
}

fn map_forward_start(mut offset: usize, edits: &[EditDelta]) -> usize {
    for edit in edits {
        if offset <= edit.start {
            continue;
        }
        let old_end = edit.start + edit.old_len;
        if offset >= old_end {
            offset = offset - edit.old_len + edit.new_len;
        } else {
            offset = edit.start + edit.new_len;
        }
    }
    offset
}

fn map_forward_end(mut offset: usize, edits: &[EditDelta]) -> usize {
    for edit in edits {
        if offset <= edit.start {
            continue;
        }
        let old_end = edit.start + edit.old_len;
        if offset >= old_end {
            offset = offset - edit.old_len + edit.new_len;
        } else {
            offset = edit.start;
        }
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optimistic_edit_shifting_keeps_tokens_aligned_before_reparse() {
        let original = "fn main() {\n    let x = 42;\n}";
        let mut syntax = EditorSyntax::new();
        syntax.install(DocumentHighlights::parse(original, "rust"), Vec::new());
        let theme = HighlightTheme::default_dark();

        // Insert "    " at start of line 1 (offset 12) before background reparse lands.
        syntax.record_delta(EditDelta {
            start: 12,
            old_len: 0,
            new_len: 4,
        });
        let edited_line = "        let x = 42;";
        let spans = syntax.line_styles(12, edited_line, &theme);
        let let_span = spans
            .iter()
            .find(|(r, _)| &edited_line[r.clone()] == "let")
            .expect("`let` stays highlighted after prefix insertion");
        let num_span = spans
            .iter()
            .find(|(r, _)| &edited_line[r.clone()] == "42")
            .expect("`42` stays highlighted after prefix insertion");
        assert_ne!(let_span.1, num_span.1);
    }
}
