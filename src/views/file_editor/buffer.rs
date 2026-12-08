//! Plain-Rust text buffer, selection, undo history, indentation, and search.

use std::ops::Range;
use std::time::{Duration, Instant};

const CHUNK_LINES: usize = 256;
const COALESCE_WINDOW: Duration = Duration::from_millis(450);
const MAX_HISTORY_ENTRIES: usize = 512;
const MAX_SEARCH_MATCHES: usize = 50_000;
const MAX_BRACKET_SCAN_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Position {
    pub(crate) line: u32,
    pub(crate) character: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) anchor: usize,
    pub(super) head: usize,
}

impl Selection {
    pub(super) const fn caret(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    pub(super) fn range(self) -> Range<usize> {
        self.start()..self.end()
    }

    pub(super) fn start(self) -> usize {
        self.anchor.min(self.head)
    }

    pub(super) fn end(self) -> usize {
        self.anchor.max(self.head)
    }

    pub(super) fn is_empty(self) -> bool {
        self.anchor == self.head
    }

    pub(super) fn reversed(self) -> bool {
        self.head < self.anchor
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EditDelta {
    pub(super) start: usize,
    pub(super) old_len: usize,
    pub(super) new_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IndentStyle {
    pub(super) use_tabs: bool,
    pub(super) width: usize,
}

impl IndentStyle {
    pub(super) fn default_for_language(language: Option<&str>) -> Self {
        match language {
            Some("go" | "make") => Self {
                use_tabs: true,
                width: 4,
            },
            Some(
                "javascript" | "typescript" | "tsx" | "json" | "yaml" | "html" | "css" | "toml"
                | "markdown" | "ruby" | "elixir" | "erb" | "ejs",
            ) => Self {
                use_tabs: false,
                width: 2,
            },
            _ => Self {
                use_tabs: false,
                width: 4,
            },
        }
    }

    pub(super) fn detect(buffer: &TextBuffer, language: Option<&str>) -> Self {
        let mut tab_lines = 0usize;
        let mut space_lines = 0usize;
        let mut diff_two = 0usize;
        let mut diff_four = 0usize;
        let mut prev_spaces = 0usize;

        for line_idx in 0..buffer.line_count().min(500) {
            let line = buffer.line(line_idx);
            if line.trim().is_empty() {
                continue;
            }
            if line.starts_with('\t') {
                tab_lines += 1;
                prev_spaces = 0;
                continue;
            }
            let spaces = line.bytes().take_while(|&b| b == b' ').count();
            if spaces > 0 {
                space_lines += 1;
                let delta = spaces.abs_diff(prev_spaces);
                if delta == 2 {
                    diff_two += 1;
                } else if delta == 4 || spaces % 4 == 0 {
                    diff_four += 1;
                } else if spaces % 2 == 0 {
                    diff_two += 1;
                }
            }
            prev_spaces = spaces;
        }

        if tab_lines == 0 && space_lines == 0 {
            return Self::default_for_language(language);
        }
        if tab_lines > space_lines {
            return Self {
                use_tabs: true,
                width: 4,
            };
        }
        let width = if diff_two > diff_four { 2 } else { 4 };
        Self {
            use_tabs: false,
            width,
        }
    }

    pub(super) fn unit(self) -> String {
        if self.use_tabs {
            "\t".to_owned()
        } else {
            " ".repeat(self.width)
        }
    }

    pub(super) fn label(self) -> String {
        if self.use_tabs {
            format!("Tabs: {}", self.width)
        } else {
            format!("Spaces: {}", self.width)
        }
    }

    pub(super) fn cycle(self) -> Self {
        match (self.use_tabs, self.width) {
            (false, 2) => Self {
                use_tabs: false,
                width: 4,
            },
            (false, _) => Self {
                use_tabs: true,
                width: 4,
            },
            (true, _) => Self {
                use_tabs: false,
                width: 2,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Insert,
    DeleteBack,
    DeleteForward,
    Other,
}

#[derive(Clone, Debug)]
struct TextChange {
    start: usize,
    old_text: String,
    new_text: String,
}

#[derive(Clone, Debug)]
struct UndoEntry {
    changes: Vec<TextChange>,
    before_selection: Selection,
    after_selection: Selection,
    kind: EditKind,
    timestamp: Instant,
    revision_before: u64,
    revision_after: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Word,
    Whitespace,
    Punctuation,
}

fn char_class(ch: char) -> CharClass {
    if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else if ch.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punctuation
    }
}

/// Line-oriented UTF-8 text buffer with O(1) line indexing and chunked byte offsets.
///
/// Every line stores its text without a trailing `\n`. `chunk_bytes[c]` stores the
/// sum of `line.len() + 1` for all lines in chunk `c`, so `len_bytes()` is always
/// `total_slot_bytes - 1` with no last-line special cases.
#[derive(Clone, Debug)]
pub(super) struct TextBuffer {
    lines: Vec<String>,
    chunk_bytes: Vec<usize>,
    total_slot_bytes: usize,
    version: u64,
}

impl TextBuffer {
    pub(super) fn from_str(text: &str) -> Self {
        let normalized = if text.contains("\r\n") {
            std::borrow::Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        let mut lines: Vec<String> = normalized.split('\n').map(str::to_owned).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let mut buffer = Self {
            lines,
            chunk_bytes: Vec::new(),
            total_slot_bytes: 0,
            version: 0,
        };
        buffer.rebuild_chunks();
        buffer
    }

    fn rebuild_chunks(&mut self) {
        self.chunk_bytes.clear();
        let mut total = 0usize;
        for chunk in self.lines.chunks(CHUNK_LINES) {
            let sum: usize = chunk.iter().map(|line| line.len() + 1).sum();
            self.chunk_bytes.push(sum);
            total += sum;
        }
        self.total_slot_bytes = total;
    }

    pub(super) fn version(&self) -> u64 {
        self.version
    }

    pub(super) fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub(super) fn len_bytes(&self) -> usize {
        self.total_slot_bytes.saturating_sub(1)
    }

    pub(super) fn line(&self, index: usize) -> &str {
        self.lines.get(index).map(String::as_str).unwrap_or("")
    }

    pub(super) fn lines(&self) -> &[String] {
        &self.lines
    }

    pub(super) fn to_string_lossy_joined(&self) -> String {
        let mut output = String::with_capacity(self.len_bytes());
        for (idx, line) in self.lines.iter().enumerate() {
            if idx > 0 {
                output.push('\n');
            }
            output.push_str(line);
        }
        output
    }

    pub(super) fn line_start_byte(&self, line_idx: usize) -> usize {
        let line_idx = line_idx.min(self.lines.len().saturating_sub(1));
        let chunk = line_idx / CHUNK_LINES;
        let mut offset: usize = self.chunk_bytes[..chunk].iter().sum();
        let start = chunk * CHUNK_LINES;
        for line in &self.lines[start..line_idx] {
            offset += line.len() + 1;
        }
        offset
    }

    pub(super) fn line_byte_range(&self, line_idx: usize) -> Range<usize> {
        let start = self.line_start_byte(line_idx);
        start..start + self.line(line_idx).len()
    }

    pub(super) fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        let byte = byte.min(self.len_bytes());
        let mut acc = 0usize;
        let mut chunk_idx = 0usize;
        while chunk_idx + 1 < self.chunk_bytes.len() && acc + self.chunk_bytes[chunk_idx] <= byte {
            acc += self.chunk_bytes[chunk_idx];
            chunk_idx += 1;
        }
        let mut line_idx = chunk_idx * CHUNK_LINES;
        let chunk_end = ((chunk_idx + 1) * CHUNK_LINES).min(self.lines.len());
        while line_idx + 1 < chunk_end && acc + self.lines[line_idx].len() < byte {
            acc += self.lines[line_idx].len() + 1;
            line_idx += 1;
        }
        let line = &self.lines[line_idx];
        let col = clamp_char_boundary_floor(line, (byte - acc).min(line.len()));
        (line_idx, col)
    }

    pub(super) fn clamp_byte(&self, byte: usize) -> usize {
        let (line, col) = self.byte_to_line_col(byte);
        self.line_start_byte(line) + col
    }

    pub(super) fn slice_to_string(&self, range: Range<usize>) -> String {
        let start = self.clamp_byte(range.start);
        let end = self.clamp_byte(range.end.max(start));
        if start == end {
            return String::new();
        }
        let (start_line, start_col) = self.byte_to_line_col(start);
        let (end_line, end_col) = self.byte_to_line_col(end);
        if start_line == end_line {
            return self.lines[start_line][start_col..end_col].to_owned();
        }
        let mut out = String::with_capacity(end - start);
        out.push_str(&self.lines[start_line][start_col..]);
        for line in &self.lines[start_line + 1..end_line] {
            out.push('\n');
            out.push_str(line);
        }
        out.push('\n');
        out.push_str(&self.lines[end_line][..end_col]);
        out
    }

    pub(super) fn replace_range(&mut self, range: Range<usize>, replacement: &str) -> EditDelta {
        let start = self.clamp_byte(range.start);
        let end = self.clamp_byte(range.end.max(start));
        let old_len = end - start;
        let replacement = if replacement.contains("\r\n") {
            std::borrow::Cow::Owned(replacement.replace("\r\n", "\n"))
        } else {
            std::borrow::Cow::Borrowed(replacement)
        };
        let new_len = replacement.len();
        if old_len == 0 && new_len == 0 {
            return EditDelta {
                start,
                old_len: 0,
                new_len: 0,
            };
        }

        let (start_line, start_col) = self.byte_to_line_col(start);
        let (end_line, end_col) = self.byte_to_line_col(end);

        if start_line == end_line && !replacement.contains('\n') {
            // Fast path: single-line edit updates one chunk sum in O(1).
            let line = &mut self.lines[start_line];
            let before_len = line.len();
            line.replace_range(start_col..end_col, &replacement);
            let after_len = line.len();
            let chunk = start_line / CHUNK_LINES;
            self.chunk_bytes[chunk] = self.chunk_bytes[chunk] + after_len - before_len;
            self.total_slot_bytes = self.total_slot_bytes + after_len - before_len;
        } else {
            let prefix = &self.lines[start_line][..start_col];
            let suffix = &self.lines[end_line][end_col..];
            let mut parts = replacement.split('\n');
            let first_part = parts.next().unwrap_or("");
            let mut new_lines = Vec::new();
            let mut first = String::with_capacity(prefix.len() + first_part.len());
            first.push_str(prefix);
            first.push_str(first_part);
            new_lines.push(first);
            for part in parts {
                new_lines.push(part.to_owned());
            }
            if let Some(last) = new_lines.last_mut() {
                last.push_str(suffix);
            }
            self.lines.splice(start_line..=end_line, new_lines);
            self.rebuild_chunks();
        }

        self.version = self.version.wrapping_add(1);
        EditDelta {
            start,
            old_len,
            new_len,
        }
    }

    pub(super) fn prev_char_byte(&self, byte: usize) -> usize {
        let (line_idx, col) = self.byte_to_line_col(byte);
        if col > 0 {
            let prev = self.lines[line_idx][..col]
                .char_indices()
                .next_back()
                .map_or(0, |(idx, _)| idx);
            self.line_start_byte(line_idx) + prev
        } else if line_idx > 0 {
            let prev_line = line_idx - 1;
            self.line_start_byte(prev_line) + self.lines[prev_line].len()
        } else {
            0
        }
    }

    pub(super) fn next_char_byte(&self, byte: usize) -> usize {
        let (line_idx, col) = self.byte_to_line_col(byte);
        let line = &self.lines[line_idx];
        if col < line.len() {
            let ch_len = line[col..].chars().next().map_or(0, char::len_utf8);
            self.line_start_byte(line_idx) + col + ch_len
        } else if line_idx + 1 < self.lines.len() {
            self.line_start_byte(line_idx + 1)
        } else {
            self.len_bytes()
        }
    }

    pub(super) fn prev_word_byte(&self, byte: usize) -> usize {
        let (line_idx, col) = self.byte_to_line_col(byte);
        if col == 0 {
            return if line_idx > 0 {
                let prev = line_idx - 1;
                self.line_start_byte(prev) + self.lines[prev].len()
            } else {
                0
            };
        }
        let prefix = &self.lines[line_idx][..col];
        let mut iter = prefix.char_indices().rev().peekable();
        // Skip trailing whitespace first so Ctrl+Left lands on the start of the previous word.
        while iter.peek().is_some_and(|&(_, ch)| ch.is_whitespace()) {
            iter.next();
        }
        let Some((mut pos, ch)) = iter.next() else {
            return self.line_start_byte(line_idx);
        };
        let target = char_class(ch);
        while let Some(&(idx, next_ch)) = iter.peek() {
            if char_class(next_ch) != target {
                break;
            }
            pos = idx;
            iter.next();
        }
        self.line_start_byte(line_idx) + pos
    }

    pub(super) fn next_word_byte(&self, byte: usize) -> usize {
        let (line_idx, col) = self.byte_to_line_col(byte);
        let line = &self.lines[line_idx];
        if col >= line.len() {
            return if line_idx + 1 < self.lines.len() {
                self.line_start_byte(line_idx + 1)
            } else {
                self.len_bytes()
            };
        }
        let suffix = &line[col..];
        let mut iter = suffix.char_indices().peekable();
        let Some(&(_, first)) = iter.peek() else {
            return self.line_start_byte(line_idx) + line.len();
        };
        let target = char_class(first);
        let mut end = 0usize;
        while let Some(&(idx, ch)) = iter.peek() {
            if char_class(ch) != target {
                break;
            }
            end = idx + ch.len_utf8();
            iter.next();
        }
        // If we started on whitespace, also advance through the following word.
        if target == CharClass::Whitespace
            && let Some(&(_, next_first)) = iter.peek()
        {
            let next_target = char_class(next_first);
            while let Some(&(idx, ch)) = iter.peek() {
                if char_class(ch) != next_target {
                    break;
                }
                end = idx + ch.len_utf8();
                iter.next();
            }
        }
        self.line_start_byte(line_idx) + col + end
    }

    pub(super) fn word_range_at(&self, byte: usize) -> Range<usize> {
        let (line_idx, col) = self.byte_to_line_col(byte);
        let line = &self.lines[line_idx];
        let line_start = self.line_start_byte(line_idx);
        if line.is_empty() {
            return line_start..line_start;
        }
        let probe_col = if col < line.len() {
            col
        } else {
            line.char_indices().next_back().map_or(0, |(idx, _)| idx)
        };
        let Some(ch) = line[probe_col..].chars().next() else {
            return line_start + col..line_start + col;
        };
        let target = char_class(ch);
        let mut start = probe_col;
        for (idx, prev) in line[..probe_col].char_indices().rev() {
            if char_class(prev) != target {
                break;
            }
            start = idx;
        }
        let mut end = probe_col + ch.len_utf8();
        for (rel_idx, next) in line[end..].char_indices() {
            if char_class(next) != target {
                break;
            }
            end = probe_col + ch.len_utf8() + rel_idx + next.len_utf8();
        }
        line_start + start..line_start + end
    }

    pub(super) fn line_full_range(&self, line_idx: usize) -> Range<usize> {
        let line_idx = line_idx.min(self.lines.len().saturating_sub(1));
        let start = self.line_start_byte(line_idx);
        let len = self.lines[line_idx].len();
        let end = if line_idx + 1 < self.lines.len() {
            start + len + 1
        } else {
            start + len
        };
        start..end
    }

    pub(super) fn byte_to_position(&self, byte: usize) -> Position {
        let (line_idx, col_byte) = self.byte_to_line_col(byte);
        let col_chars = self.lines[line_idx][..col_byte].chars().count();
        Position {
            line: line_idx as u32,
            character: col_chars as u32,
        }
    }

    pub(super) fn position_to_byte(&self, position: Position) -> usize {
        let line_idx = (position.line as usize).min(self.lines.len().saturating_sub(1));
        let line = &self.lines[line_idx];
        let col_byte = line
            .char_indices()
            .nth(position.character as usize)
            .map_or(line.len(), |(idx, _)| idx);
        self.line_start_byte(line_idx) + col_byte
    }

    pub(super) fn byte_to_utf16(&self, byte: usize) -> usize {
        let (target_line, target_col) = self.byte_to_line_col(byte);
        let mut units = 0usize;
        for line in &self.lines[..target_line] {
            units += line.encode_utf16().count() + 1;
        }
        units += self.lines[target_line][..target_col].encode_utf16().count();
        units
    }

    pub(super) fn utf16_to_byte(&self, target_utf16: usize) -> usize {
        let mut units = 0usize;
        for (idx, line) in self.lines.iter().enumerate() {
            let line_units = line.encode_utf16().count();
            if target_utf16 <= units + line_units {
                let mut rem = target_utf16 - units;
                let mut col = 0usize;
                for ch in line.chars() {
                    let ch_u16 = ch.len_utf16();
                    if rem < ch_u16 {
                        break;
                    }
                    rem -= ch_u16;
                    col += ch.len_utf8();
                }
                return self.line_start_byte(idx) + col;
            }
            units += line_units;
            if idx + 1 < self.lines.len() {
                if target_utf16 == units + 1 {
                    return self.line_start_byte(idx + 1);
                }
                units += 1;
            }
        }
        self.len_bytes()
    }

    /// Find a matching `()`, `[]`, or `{}` pair adjacent to `cursor_byte`.
    /// Walks `(line_idx, col)` directly across lines in O(1) per character.
    pub(super) fn matching_bracket(&self, cursor_byte: usize) -> Option<(usize, usize)> {
        let try_at = |origin: usize| -> Option<(usize, usize)> {
            let (mut line_idx, mut col) = self.byte_to_line_col(origin);
            let ch = self.lines.get(line_idx)?.get(col..)?.chars().next()?;
            let (open, close, forward) = bracket_pair(ch)?;
            let mut depth = 1usize;
            let mut scanned = 0usize;
            let mut byte_pos = origin;
            if forward {
                let first_len = ch.len_utf8();
                col += first_len;
                byte_pos += first_len;
                while scanned < MAX_BRACKET_SCAN_BYTES {
                    let line = &self.lines[line_idx];
                    if col < line.len() {
                        let c = line[col..].chars().next()?;
                        let len = c.len_utf8();
                        scanned += len;
                        if c == open {
                            depth += 1;
                        } else if c == close {
                            depth -= 1;
                            if depth == 0 {
                                return Some((origin, byte_pos));
                            }
                        }
                        col += len;
                        byte_pos += len;
                    } else if line_idx + 1 < self.lines.len() {
                        line_idx += 1;
                        col = 0;
                        byte_pos += 1; // newline
                        scanned += 1;
                    } else {
                        break;
                    }
                }
            } else {
                while scanned < MAX_BRACKET_SCAN_BYTES && byte_pos > 0 {
                    if col > 0 {
                        let c = self.lines[line_idx][..col].chars().next_back()?;
                        let len = c.len_utf8();
                        col -= len;
                        byte_pos -= len;
                        scanned += len;
                        if c == close {
                            depth += 1;
                        } else if c == open {
                            depth -= 1;
                            if depth == 0 {
                                return Some((byte_pos, origin));
                            }
                        }
                    } else if line_idx > 0 {
                        line_idx -= 1;
                        col = self.lines[line_idx].len();
                        byte_pos -= 1; // newline
                        scanned += 1;
                    } else {
                        break;
                    }
                }
            }
            None
        };

        if cursor_byte > 0 {
            let prev = self.prev_char_byte(cursor_byte);
            if let Some(found) = try_at(prev) {
                return Some(found);
            }
        }
        try_at(cursor_byte)
    }

    /// Count Unicode scalar values inside `range` without allocating a copy.
    pub(super) fn count_chars_in_range(&self, range: Range<usize>) -> usize {
        let start = self.clamp_byte(range.start);
        let end = self.clamp_byte(range.end.max(start));
        if start == end {
            return 0;
        }
        let (start_line, start_col) = self.byte_to_line_col(start);
        let (end_line, end_col) = self.byte_to_line_col(end);
        if start_line == end_line {
            return self.lines[start_line][start_col..end_col].chars().count();
        }
        let mut count = self.lines[start_line][start_col..].chars().count();
        for line in &self.lines[start_line + 1..end_line] {
            count += 1 + line.chars().count();
        }
        count + 1 + self.lines[end_line][..end_col].chars().count()
    }
}

fn bracket_pair(ch: char) -> Option<(char, char, bool)> {
    match ch {
        '(' => Some(('(', ')', true)),
        ')' => Some(('(', ')', false)),
        '[' => Some(('[', ']', true)),
        ']' => Some(('[', ']', false)),
        '{' => Some(('{', '}', true)),
        '}' => Some(('{', '}', false)),
        _ => None,
    }
}

pub(super) fn clamp_char_boundary_floor(text: &str, mut byte: usize) -> usize {
    byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

pub(super) fn clamp_char_boundary_ceil(text: &str, mut byte: usize) -> usize {
    byte = byte.min(text.len());
    while byte < text.len() && !text.is_char_boundary(byte) {
        byte += 1;
    }
    byte
}

/// Expand tabs to visual spaces using exact tab stops. When the slice has no
/// tabs, avoids allocating both the display string and the byte map.
pub(super) fn expand_tabs(
    line: &str,
    tab_width: usize,
) -> (std::borrow::Cow<'_, str>, Option<Vec<usize>>) {
    let tab_width = tab_width.max(1);
    if !line.contains('\t') {
        return (std::borrow::Cow::Borrowed(line), None);
    }
    let mut out = String::with_capacity(line.len() + 16);
    let mut map = vec![0usize; line.len() + 1];
    let mut col_chars = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        let out_start = out.len();
        for slot in &mut map[byte_idx..byte_idx + ch.len_utf8()] {
            *slot = out_start;
        }
        if ch == '\t' {
            let spaces = tab_width - (col_chars % tab_width);
            for _ in 0..spaces {
                out.push(' ');
            }
            col_chars += spaces;
        } else {
            out.push(ch);
            col_chars += 1;
        }
    }
    map[line.len()] = out.len();
    (std::borrow::Cow::Owned(out), Some(map))
}

#[inline]
pub(super) fn map_orig_to_exp(map: Option<&[usize]>, orig_byte: usize) -> usize {
    match map {
        Some(map) => map[orig_byte.min(map.len().saturating_sub(1))],
        None => orig_byte,
    }
}

pub(super) fn expanded_byte_to_original(
    line: &str,
    map: Option<&[usize]>,
    expanded_byte: usize,
) -> usize {
    let Some(map) = map else {
        return clamp_char_boundary_floor(line, expanded_byte);
    };
    // Binary search on monotonic `map` (O(log N) instead of O(N) linear scan).
    let idx = map.partition_point(|&exp| exp < expanded_byte);
    let upper = clamp_char_boundary_ceil(line, idx.min(line.len()));
    let lower = if upper > 0 {
        line[..upper]
            .char_indices()
            .next_back()
            .map_or(0, |(pos, _)| pos)
    } else {
        0
    };
    if map[upper].abs_diff(expanded_byte) <= map[lower].abs_diff(expanded_byte) {
        upper
    } else {
        lower
    }
}

/// Visual column (counting tabs to tab stops, other chars as 1) of `col_byte` in `line`.
pub(super) fn visual_column(line: &str, col_byte: usize, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    let col_byte = clamp_char_boundary_floor(line, col_byte);
    let mut col = 0usize;
    for ch in line[..col_byte].chars() {
        if ch == '\t' {
            col += tab_width - (col % tab_width);
        } else {
            col += 1;
        }
    }
    col
}

/// Byte offset in `line` whose visual column is closest to `target_col`.
pub(super) fn byte_for_visual_column(line: &str, target_col: usize, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    let mut col = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        let width = if ch == '\t' {
            tab_width - (col % tab_width)
        } else {
            1
        };
        if col + width > target_col {
            return if target_col - col < (col + width) - target_col {
                byte_idx
            } else {
                byte_idx + ch.len_utf8()
            };
        }
        col += width;
    }
    line.len()
}

enum PreparedQuery<'a> {
    Exact(&'a str),
    AsciiLower(Vec<u8>),
    UnicodeLower(Vec<char>),
}

impl<'a> PreparedQuery<'a> {
    fn new(query: &'a str, case_sensitive: bool) -> Self {
        if case_sensitive {
            Self::Exact(query)
        } else if query.is_ascii() {
            Self::AsciiLower(query.bytes().map(|b| b.to_ascii_lowercase()).collect())
        } else {
            Self::UnicodeLower(query.chars().flat_map(char::to_lowercase).collect())
        }
    }
}

pub(super) fn find_matches(
    buffer: &TextBuffer,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let prepared = PreparedQuery::new(query, case_sensitive);
    let mut matches = Vec::new();
    if query.contains('\n') {
        let full = buffer.to_string_lossy_joined();
        collect_line_matches(&full, 0, &prepared, whole_word, &mut matches);
        return matches;
    }

    let mut line_start = 0usize;
    for line in buffer.lines() {
        collect_line_matches(line, line_start, &prepared, whole_word, &mut matches);
        if matches.len() >= MAX_SEARCH_MATCHES {
            break;
        }
        line_start += line.len() + 1;
    }
    matches
}

fn collect_line_matches(
    haystack: &str,
    base_offset: usize,
    prepared: &PreparedQuery<'_>,
    whole_word: bool,
    out: &mut Vec<Range<usize>>,
) {
    match prepared {
        PreparedQuery::Exact(query) => {
            if query.is_empty() || haystack.len() < query.len() {
                return;
            }
            let mut cursor = 0usize;
            while let Some(rel) = haystack[cursor..].find(query) {
                let start = cursor + rel;
                let end = start + query.len();
                if !whole_word || is_whole_word_match(haystack, start, end) {
                    out.push(base_offset + start..base_offset + end);
                    if out.len() >= MAX_SEARCH_MATCHES {
                        return;
                    }
                    // Advance past the full non-overlapping match so Replace All stays sound.
                    cursor = end;
                } else {
                    cursor = start + query.chars().next().map_or(1, char::len_utf8);
                }
            }
        }
        PreparedQuery::AsciiLower(needle) => {
            let nlen = needle.len();
            if nlen == 0 || haystack.len() < nlen {
                return;
            }
            let bytes = haystack.as_bytes();
            let first = needle[0];
            let mut idx = 0usize;
            while idx + nlen <= bytes.len() {
                if bytes[idx].to_ascii_lowercase() == first
                    && bytes[idx..idx + nlen]
                        .iter()
                        .zip(needle)
                        .all(|(h, n)| h.to_ascii_lowercase() == *n)
                    && haystack.is_char_boundary(idx)
                    && haystack.is_char_boundary(idx + nlen)
                {
                    let end = idx + nlen;
                    if !whole_word || is_whole_word_match(haystack, idx, end) {
                        out.push(base_offset + idx..base_offset + end);
                        if out.len() >= MAX_SEARCH_MATCHES {
                            return;
                        }
                        idx = end;
                        continue;
                    }
                }
                idx += 1;
            }
        }
        PreparedQuery::UnicodeLower(needle) => {
            if needle.is_empty() {
                return;
            }
            let mut lower_chars: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
            for (byte_idx, ch) in haystack.char_indices() {
                let end = byte_idx + ch.len_utf8();
                for lower in ch.to_lowercase() {
                    lower_chars.push((lower, byte_idx, end));
                }
            }
            if lower_chars.len() < needle.len() {
                return;
            }
            let mut i = 0usize;
            while i + needle.len() <= lower_chars.len() {
                if lower_chars[i..i + needle.len()]
                    .iter()
                    .zip(needle)
                    .all(|((ch, _, _), n)| ch == n)
                {
                    let start = lower_chars[i].1;
                    let end = lower_chars[i + needle.len() - 1].2;
                    if !whole_word || is_whole_word_match(haystack, start, end) {
                        out.push(base_offset + start..base_offset + end);
                        if out.len() >= MAX_SEARCH_MATCHES {
                            return;
                        }
                        i += needle.len();
                        continue;
                    }
                }
                i += 1;
            }
        }
    }
}

fn is_whole_word_match(text: &str, start: usize, end: usize) -> bool {
    let before_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| char_class(ch) != CharClass::Word);
    let after_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|ch| char_class(ch) != CharClass::Word);
    before_ok && after_ok
}

pub(super) enum CommentSyntax {
    Line(&'static str),
    Block(&'static str, &'static str),
}

pub(super) fn comment_syntax(language: Option<&str>) -> Option<CommentSyntax> {
    match language? {
        "rust" | "javascript" | "typescript" | "tsx" | "go" | "c" | "cpp" | "csharp" | "java"
        | "scala" | "swift" | "zig" | "proto" => Some(CommentSyntax::Line("//")),
        "python" | "ruby" | "bash" | "toml" | "yaml" | "make" | "cmake" | "elixir" | "graphql" => {
            Some(CommentSyntax::Line("#"))
        }
        "sql" => Some(CommentSyntax::Line("--")),
        "css" => Some(CommentSyntax::Block("/*", "*/")),
        "html" | "erb" | "ejs" | "markdown" => Some(CommentSyntax::Block("<!--", "-->")),
        _ => None,
    }
}

/// Complete stateful editing model: buffer, selection, undo/redo, goal column,
/// indentation style, and revision-based dirty tracking.
pub(super) struct EditorDoc {
    pub(super) buffer: TextBuffer,
    pub(super) selection: Selection,
    pub(super) goal_column: Option<usize>,
    pub(super) indent: IndentStyle,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    next_revision: u64,
    current_revision: u64,
    saved_revision: Option<u64>,
    in_flight_save_revision: Option<u64>,
}

impl EditorDoc {
    pub(super) fn new(text: &str, language: Option<&str>) -> Self {
        let buffer = TextBuffer::from_str(text);
        let indent = IndentStyle::detect(&buffer, language);
        Self {
            buffer,
            selection: Selection::caret(0),
            goal_column: None,
            indent,
            undo: Vec::new(),
            redo: Vec::new(),
            next_revision: 1,
            current_revision: 0,
            saved_revision: Some(0),
            in_flight_save_revision: None,
        }
    }

    pub(super) fn reset(&mut self, text: &str, language: Option<&str>) {
        self.buffer = TextBuffer::from_str(text);
        self.indent = IndentStyle::detect(&self.buffer, language);
        self.selection = Selection::caret(0);
        self.goal_column = None;
        self.undo.clear();
        self.redo.clear();
        self.current_revision = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1);
        self.saved_revision = Some(self.current_revision);
        self.in_flight_save_revision = None;
    }

    pub(super) fn revision(&self) -> u64 {
        self.current_revision
    }

    pub(super) fn begin_save(&mut self, revision: u64) {
        self.in_flight_save_revision = Some(revision);
    }

    pub(super) fn finish_save(&mut self, saved: Option<u64>) {
        self.in_flight_save_revision = None;
        if let Some(revision) = saved {
            self.saved_revision = Some(revision);
        }
    }

    pub(super) fn mark_saved(&mut self, revision: u64) {
        self.finish_save(Some(revision));
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.saved_revision != Some(self.current_revision)
    }

    pub(super) fn cursor_position(&self) -> Position {
        self.buffer.byte_to_position(self.selection.head)
    }

    pub(super) fn set_cursor_position(&mut self, position: Position) {
        let byte = self.buffer.position_to_byte(position);
        self.selection = Selection::caret(byte);
        self.goal_column = None;
    }

    pub(super) fn selected_text(&self) -> String {
        self.buffer.slice_to_string(self.selection.range())
    }

    pub(super) fn selected_char_count(&self) -> usize {
        self.buffer.count_chars_in_range(self.selection.range())
    }

    pub(super) fn select_all(&mut self) {
        self.selection = Selection {
            anchor: 0,
            head: self.buffer.len_bytes(),
        };
        self.goal_column = None;
    }

    pub(super) fn select_line(&mut self) {
        let (line_idx, _) = self.buffer.byte_to_line_col(self.selection.head);
        let range = self.buffer.line_full_range(line_idx);
        self.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        self.goal_column = None;
    }

    pub(super) fn collapse_selection(&mut self) {
        self.selection = Selection::caret(self.selection.head);
        self.goal_column = None;
    }

    fn record_single_edit(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        after_selection: Selection,
        kind: EditKind,
        force_new_group: bool,
    ) -> EditDelta {
        let start = self.buffer.clamp_byte(range.start);
        let end = self.buffer.clamp_byte(range.end.max(start));
        let old_text = self.buffer.slice_to_string(start..end);
        let normalized_new = if replacement.contains("\r\n") {
            replacement.replace("\r\n", "\n")
        } else {
            replacement.to_owned()
        };
        if old_text == normalized_new {
            self.selection = after_selection;
            return EditDelta {
                start,
                old_len: 0,
                new_len: 0,
            };
        }

        let before_selection = self.selection;
        let delta = self.buffer.replace_range(start..end, &normalized_new);
        self.selection = Selection {
            anchor: self.buffer.clamp_byte(after_selection.anchor),
            head: self.buffer.clamp_byte(after_selection.head),
        };
        self.goal_column = None;
        self.redo.clear();

        let now = Instant::now();
        let can_coalesce = !force_new_group
            && kind != EditKind::Other
            && self.saved_revision != Some(self.current_revision)
            && self.in_flight_save_revision != Some(self.current_revision)
            && self.undo.last().is_some_and(|last| {
                if last.kind != kind || now.duration_since(last.timestamp) > COALESCE_WINDOW {
                    return false;
                }
                if last.changes.len() != 1 {
                    return false;
                }
                let prev = &last.changes[0];
                match kind {
                    EditKind::Insert => {
                        old_text.is_empty()
                            && !normalized_new.contains('\n')
                            && normalized_new.len() <= 4
                            && start == prev.start + prev.new_text.len()
                    }
                    EditKind::DeleteBack => {
                        normalized_new.is_empty()
                            && prev.new_text.is_empty()
                            && !old_text.contains('\n')
                            && old_text.len() <= 4
                            && end == prev.start
                    }
                    EditKind::DeleteForward => {
                        normalized_new.is_empty()
                            && prev.new_text.is_empty()
                            && !old_text.contains('\n')
                            && old_text.len() <= 4
                            && start == prev.start
                    }
                    EditKind::Other => false,
                }
            });

        if can_coalesce && let Some(last) = self.undo.last_mut() {
            let prev = &mut last.changes[0];
            match kind {
                EditKind::Insert => {
                    prev.new_text.push_str(&normalized_new);
                }
                EditKind::DeleteBack => {
                    prev.start = start;
                    prev.old_text.insert_str(0, &old_text);
                }
                EditKind::DeleteForward => {
                    prev.old_text.push_str(&old_text);
                }
                EditKind::Other => {}
            }
            last.after_selection = self.selection;
            last.timestamp = now;
            // Bump revision so a save that captured the earlier coalesced state
            // stays distinct from this newer text.
            let next_rev = self.next_revision;
            self.next_revision = self.next_revision.wrapping_add(1);
            self.current_revision = next_rev;
            last.revision_after = next_rev;
            return delta;
        }

        let revision_before = self.current_revision;
        let revision_after = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1);
        self.current_revision = revision_after;

        self.undo.push(UndoEntry {
            changes: vec![TextChange {
                start,
                old_text,
                new_text: normalized_new,
            }],
            before_selection,
            after_selection: self.selection,
            kind,
            timestamp: now,
            revision_before,
            revision_after,
        });
        if self.undo.len() > MAX_HISTORY_ENTRIES {
            let overflow = self.undo.len() - MAX_HISTORY_ENTRIES;
            self.undo.drain(0..overflow);
        }
        delta
    }

    pub(super) fn apply_batch_edits(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        after_selection: Selection,
    ) -> Vec<EditDelta> {
        if edits.is_empty() {
            return Vec::new();
        }
        let before_selection = self.selection;
        let mut changes = Vec::with_capacity(edits.len());
        let mut deltas = Vec::with_capacity(edits.len());
        for (range, replacement) in edits {
            let start = self.buffer.clamp_byte(range.start);
            let end = self.buffer.clamp_byte(range.end.max(start));
            let old_text = self.buffer.slice_to_string(start..end);
            let new_text = if replacement.contains("\r\n") {
                replacement.replace("\r\n", "\n")
            } else {
                replacement
            };
            if old_text == new_text {
                continue;
            }
            let delta = self.buffer.replace_range(start..end, &new_text);
            deltas.push(delta);
            changes.push(TextChange {
                start,
                old_text,
                new_text,
            });
        }
        if changes.is_empty() {
            return deltas;
        }
        self.selection = Selection {
            anchor: self.buffer.clamp_byte(after_selection.anchor),
            head: self.buffer.clamp_byte(after_selection.head),
        };
        self.goal_column = None;
        self.redo.clear();
        let revision_before = self.current_revision;
        let revision_after = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1);
        self.current_revision = revision_after;
        self.undo.push(UndoEntry {
            changes,
            before_selection,
            after_selection: self.selection,
            kind: EditKind::Other,
            timestamp: Instant::now(),
            revision_before,
            revision_after,
        });
        if self.undo.len() > MAX_HISTORY_ENTRIES {
            let overflow = self.undo.len() - MAX_HISTORY_ENTRIES;
            self.undo.drain(0..overflow);
        }
        deltas
    }

    pub(super) fn insert_text(&mut self, text: &str, force_new_group: bool) -> EditDelta {
        let range = self.selection.range();
        let normalized_len = if text.contains("\r\n") {
            text.replace("\r\n", "\n").len()
        } else {
            text.len()
        };
        let new_head = range.start + normalized_len;
        let kind = if !force_new_group && !text.contains('\n') && text.len() <= 4 {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.record_single_edit(
            range,
            text,
            Selection::caret(new_head),
            kind,
            force_new_group,
        )
    }

    pub(super) fn replace_range_for_ime(
        &mut self,
        range: Range<usize>,
        text: &str,
        new_cursor: usize,
    ) -> EditDelta {
        let kind = if !text.contains('\n') && text.len() <= 4 {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.record_single_edit(range, text, Selection::caret(new_cursor), kind, false)
    }

    pub(super) fn insert_newline_auto_indent(&mut self) -> EditDelta {
        let range = self.selection.range();
        let (line_idx, col) = self.buffer.byte_to_line_col(range.start);
        let line = self.buffer.line(line_idx);
        let leading: String = line
            .chars()
            .take_while(|&ch| ch == ' ' || ch == '\t')
            .collect();
        let before_cursor = line[..col].trim_end();
        let after_cursor = if range.is_empty() {
            line[col..].trim_start()
        } else {
            ""
        };
        let opens_block = before_cursor.ends_with('{')
            || before_cursor.ends_with('[')
            || before_cursor.ends_with('(')
            || before_cursor.ends_with(':');
        let closes_pair = matches!(
            (
                before_cursor.chars().next_back(),
                after_cursor.chars().next()
            ),
            (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
        );

        let indent_unit = self.indent.unit();
        if closes_pair {
            let inner = format!("{leading}{indent_unit}");
            let inserted = format!("\n{inner}\n{leading}");
            let caret = range.start + 1 + inner.len();
            self.record_single_edit(
                range,
                &inserted,
                Selection::caret(caret),
                EditKind::Other,
                true,
            )
        } else if opens_block {
            let inserted = format!("\n{leading}{indent_unit}");
            let caret = range.start + inserted.len();
            self.record_single_edit(
                range,
                &inserted,
                Selection::caret(caret),
                EditKind::Other,
                true,
            )
        } else {
            // Trim leading indent to no longer than the cursor column so pressing
            // Enter inside leading whitespace doesn't duplicate spaces.
            let prefix_ws = leading.len().min(col);
            let inserted = format!("\n{}", &leading[..prefix_ws]);
            let caret = range.start + inserted.len();
            self.record_single_edit(
                range,
                &inserted,
                Selection::caret(caret),
                EditKind::Other,
                true,
            )
        }
    }

    pub(super) fn backspace(&mut self) -> EditDelta {
        if !self.selection.is_empty() {
            let range = self.selection.range();
            return self.record_single_edit(
                range.clone(),
                "",
                Selection::caret(range.start),
                EditKind::Other,
                true,
            );
        }
        let head = self.selection.head;
        if head == 0 {
            return EditDelta {
                start: 0,
                old_len: 0,
                new_len: 0,
            };
        }
        // Smart space-indent backspace: if everything before the caret on this
        // line is spaces and we're using space indentation, delete back to the
        // previous tab stop.
        let (line_idx, col) = self.buffer.byte_to_line_col(head);
        let line = self.buffer.line(line_idx);
        let delete_start =
            if !self.indent.use_tabs && col > 0 && line[..col].bytes().all(|b| b == b' ') {
                let step = col % self.indent.width;
                let count = if step == 0 { self.indent.width } else { step };
                head.saturating_sub(count.min(col))
            } else {
                self.buffer.prev_char_byte(head)
            };
        let kind = if head - delete_start <= 4 {
            EditKind::DeleteBack
        } else {
            EditKind::Other
        };
        self.record_single_edit(
            delete_start..head,
            "",
            Selection::caret(delete_start),
            kind,
            false,
        )
    }

    pub(super) fn delete_forward(&mut self) -> EditDelta {
        if !self.selection.is_empty() {
            let range = self.selection.range();
            return self.record_single_edit(
                range.clone(),
                "",
                Selection::caret(range.start),
                EditKind::Other,
                true,
            );
        }
        let head = self.selection.head;
        if head >= self.buffer.len_bytes() {
            return EditDelta {
                start: head,
                old_len: 0,
                new_len: 0,
            };
        }
        let next = self.buffer.next_char_byte(head);
        self.record_single_edit(
            head..next,
            "",
            Selection::caret(head),
            EditKind::DeleteForward,
            false,
        )
    }

    pub(super) fn delete_word_left(&mut self) -> EditDelta {
        if !self.selection.is_empty() {
            return self.backspace();
        }
        let head = self.selection.head;
        let start = self.buffer.prev_word_byte(head);
        self.record_single_edit(
            start..head,
            "",
            Selection::caret(start),
            EditKind::Other,
            true,
        )
    }

    pub(super) fn delete_word_right(&mut self) -> EditDelta {
        if !self.selection.is_empty() {
            return self.delete_forward();
        }
        let head = self.selection.head;
        let end = self.buffer.next_word_byte(head);
        self.record_single_edit(head..end, "", Selection::caret(head), EditKind::Other, true)
    }

    pub(super) fn delete_lines(&mut self) -> EditDelta {
        let (first_line, last_line) = self.selected_line_bounds();
        let line_count = self.buffer.line_count();
        let start = if first_line > 0 && last_line + 1 == line_count {
            self.buffer.line_start_byte(first_line) - 1
        } else {
            self.buffer.line_start_byte(first_line)
        };
        let end = if last_line + 1 < line_count {
            self.buffer.line_start_byte(last_line + 1)
        } else {
            self.buffer.len_bytes()
        };
        let target_line = first_line.min(line_count.saturating_sub(last_line - first_line + 2));
        let delta = self.record_single_edit(
            start..end,
            "",
            Selection::caret(start),
            EditKind::Other,
            true,
        );
        let new_byte = self
            .buffer
            .line_start_byte(target_line.min(self.buffer.line_count() - 1));
        self.selection = Selection::caret(new_byte);
        if let Some(last) = self.undo.last_mut() {
            last.after_selection = self.selection;
        }
        delta
    }

    pub(super) fn indent_selection(&mut self) -> Vec<EditDelta> {
        let (first_line, last_line) = self.selected_line_bounds();
        if self.selection.is_empty() || first_line == last_line {
            if !self.selection.is_empty() && first_line == last_line {
                // Single-line selection covering the whole line indents the line;
                // partial selection replaces with tab/spaces.
                let line_range = self.buffer.line_byte_range(first_line);
                if self.selection.start() == line_range.start
                    && self.selection.end() >= line_range.end
                {
                    return self.indent_lines(first_line, last_line);
                }
            }
            let text = if self.indent.use_tabs {
                "\t".to_owned()
            } else {
                let (line_idx, col) = self.buffer.byte_to_line_col(self.selection.start());
                let vis = visual_column(self.buffer.line(line_idx), col, self.indent.width);
                let spaces = self.indent.width - (vis % self.indent.width);
                " ".repeat(spaces)
            };
            return vec![self.insert_text(&text, true)];
        }
        self.indent_lines(first_line, last_line)
    }

    fn indent_lines(&mut self, first_line: usize, last_line: usize) -> Vec<EditDelta> {
        let unit = self.indent.unit();
        let unit_len = unit.len();
        let old_sel = self.selection;
        let mut edits = Vec::new();
        let mut added_before_anchor = 0usize;
        let mut added_before_head = 0usize;
        for line_idx in (first_line..=last_line).rev() {
            if self.buffer.line(line_idx).is_empty() && first_line != last_line {
                continue;
            }
            let line_start = self.buffer.line_start_byte(line_idx);
            if line_start <= old_sel.anchor {
                added_before_anchor += unit_len;
            }
            if line_start <= old_sel.head {
                added_before_head += unit_len;
            }
            edits.push((line_start..line_start, unit.clone()));
        }
        let after = Selection {
            anchor: old_sel.anchor + added_before_anchor,
            head: old_sel.head + added_before_head,
        };
        self.apply_batch_edits(edits, after)
    }

    pub(super) fn outdent_selection(&mut self) -> Vec<EditDelta> {
        let (first_line, last_line) = self.selected_line_bounds();
        let old_sel = self.selection;
        let mut edits = Vec::new();
        let mut removed_before_anchor = 0usize;
        let mut removed_before_head = 0usize;
        for line_idx in (first_line..=last_line).rev() {
            let line = self.buffer.line(line_idx);
            let remove_len = if line.starts_with('\t') {
                1
            } else {
                line.bytes()
                    .take(self.indent.width)
                    .take_while(|&b| b == b' ')
                    .count()
            };
            if remove_len == 0 {
                continue;
            }
            let line_start = self.buffer.line_start_byte(line_idx);
            if old_sel.anchor > line_start {
                removed_before_anchor += remove_len.min(old_sel.anchor - line_start);
            }
            if old_sel.head > line_start {
                removed_before_head += remove_len.min(old_sel.head - line_start);
            }
            edits.push((line_start..line_start + remove_len, String::new()));
        }
        let after = Selection {
            anchor: old_sel.anchor.saturating_sub(removed_before_anchor),
            head: old_sel.head.saturating_sub(removed_before_head),
        };
        self.apply_batch_edits(edits, after)
    }

    pub(super) fn toggle_comment(&mut self, language: Option<&str>) -> Vec<EditDelta> {
        let Some(syntax) = comment_syntax(language) else {
            return Vec::new();
        };
        let (first_line, last_line) = self.selected_line_bounds();
        match syntax {
            CommentSyntax::Line(prefix) => {
                let mut min_indent = usize::MAX;
                let mut all_commented = true;
                let mut has_non_empty = false;
                for line_idx in first_line..=last_line {
                    let line = self.buffer.line(line_idx);
                    if line.trim().is_empty() {
                        continue;
                    }
                    has_non_empty = true;
                    let indent = line
                        .bytes()
                        .take_while(|&b| b == b' ' || b == b'\t')
                        .count();
                    min_indent = min_indent.min(indent);
                    if !line[indent..].starts_with(prefix) {
                        all_commented = false;
                    }
                }
                if !has_non_empty {
                    min_indent = 0;
                    all_commented = false;
                }
                let old_sel = self.selection;
                let mut anchor_delta: isize = 0;
                let mut head_delta: isize = 0;
                let mut edits = Vec::new();
                for line_idx in (first_line..=last_line).rev() {
                    let line = self.buffer.line(line_idx);
                    if has_non_empty && line.trim().is_empty() {
                        continue;
                    }
                    let line_start = self.buffer.line_start_byte(line_idx);
                    if all_commented {
                        let indent = line
                            .bytes()
                            .take_while(|&b| b == b' ' || b == b'\t')
                            .count();
                        let after_prefix = indent + prefix.len();
                        let remove_len = if line.as_bytes().get(after_prefix) == Some(&b' ') {
                            prefix.len() + 1
                        } else {
                            prefix.len()
                        };
                        let edit_pos = line_start + indent;
                        if old_sel.anchor > edit_pos {
                            anchor_delta -= remove_len.min(old_sel.anchor - edit_pos) as isize;
                        }
                        if old_sel.head > edit_pos {
                            head_delta -= remove_len.min(old_sel.head - edit_pos) as isize;
                        }
                        edits.push((edit_pos..edit_pos + remove_len, String::new()));
                    } else {
                        let insert_pos = line_start + min_indent.min(line.len());
                        let inserted = format!("{prefix} ");
                        if old_sel.anchor >= insert_pos {
                            anchor_delta += inserted.len() as isize;
                        }
                        if old_sel.head >= insert_pos {
                            head_delta += inserted.len() as isize;
                        }
                        edits.push((insert_pos..insert_pos, inserted));
                    }
                }
                let after = Selection {
                    anchor: (old_sel.anchor as isize + anchor_delta).max(0) as usize,
                    head: (old_sel.head as isize + head_delta).max(0) as usize,
                };
                self.apply_batch_edits(edits, after)
            }
            CommentSyntax::Block(open, close) => {
                let line_start = self.buffer.line_start_byte(first_line);
                let line_end = self.buffer.line_byte_range(last_line).end;
                let text = self.buffer.slice_to_string(line_start..line_end);
                let trimmed = text.trim();
                let replacement = if trimmed.starts_with(open) && trimmed.ends_with(close) {
                    let inner = &trimmed[open.len()..trimmed.len() - close.len()];
                    let inner = inner.strip_prefix(' ').unwrap_or(inner);
                    let inner = inner.strip_suffix(' ').unwrap_or(inner);
                    let leading: String = text
                        .chars()
                        .take_while(|&c| c == ' ' || c == '\t')
                        .collect();
                    format!("{leading}{inner}")
                } else {
                    let leading: String = text
                        .chars()
                        .take_while(|&c| c == ' ' || c == '\t')
                        .collect();
                    format!(
                        "{leading}{open} {} {close}",
                        text[leading.len()..].trim_end()
                    )
                };
                let new_head = line_start + replacement.len();
                vec![self.record_single_edit(
                    line_start..line_end,
                    &replacement,
                    Selection::caret(new_head),
                    EditKind::Other,
                    true,
                )]
            }
        }
    }

    pub(super) fn move_lines(&mut self, down: bool) -> Option<EditDelta> {
        let (first_line, last_line) = self.selected_line_bounds();
        let line_count = self.buffer.line_count();
        if (!down && first_line == 0) || (down && last_line + 1 >= line_count) {
            return None;
        }
        let old_sel = self.selection;
        let (span_first, span_last) = if down {
            (first_line, last_line + 1)
        } else {
            (first_line - 1, last_line)
        };
        let span_start = self.buffer.line_start_byte(span_first);
        let span_end = self.buffer.line_byte_range(span_last).end;
        let mut rebuilt = String::with_capacity(span_end - span_start);
        let shift: isize;
        if down {
            let moved_below = self.buffer.line(last_line + 1);
            shift = (moved_below.len() + 1) as isize;
            rebuilt.push_str(moved_below);
            for line_idx in first_line..=last_line {
                rebuilt.push('\n');
                rebuilt.push_str(self.buffer.line(line_idx));
            }
        } else {
            let moved_above = self.buffer.line(first_line - 1);
            shift = -((moved_above.len() + 1) as isize);
            for (i, line_idx) in (first_line..=last_line).enumerate() {
                if i > 0 {
                    rebuilt.push('\n');
                }
                rebuilt.push_str(self.buffer.line(line_idx));
            }
            rebuilt.push('\n');
            rebuilt.push_str(moved_above);
        }
        let after = Selection {
            anchor: (old_sel.anchor as isize + shift).max(0) as usize,
            head: (old_sel.head as isize + shift).max(0) as usize,
        };
        Some(self.record_single_edit(span_start..span_end, &rebuilt, after, EditKind::Other, true))
    }

    pub(super) fn duplicate_selection_or_lines(&mut self) -> EditDelta {
        if !self.selection.is_empty() {
            let range = self.selection.range();
            let text = self.buffer.slice_to_string(range.clone());
            let new_start = range.end;
            let new_end = new_start + text.len();
            return self.record_single_edit(
                range.end..range.end,
                &text,
                Selection {
                    anchor: new_start,
                    head: new_end,
                },
                EditKind::Other,
                true,
            );
        }
        let (first_line, last_line) = self.selected_line_bounds();
        let block_start = self.buffer.line_start_byte(first_line);
        let block_end = self.buffer.line_byte_range(last_line).end;
        let block = self.buffer.slice_to_string(block_start..block_end);
        let inserted = format!("\n{block}");
        let shift = inserted.len();
        let after = Selection {
            anchor: self.selection.anchor + shift,
            head: self.selection.head + shift,
        };
        self.record_single_edit(
            block_end..block_end,
            &inserted,
            after,
            EditKind::Other,
            true,
        )
    }

    pub(super) fn undo(&mut self) -> Vec<EditDelta> {
        let Some(entry) = self.undo.pop() else {
            return Vec::new();
        };
        let mut deltas = Vec::with_capacity(entry.changes.len());
        for change in entry.changes.iter().rev() {
            let end = change.start + change.new_text.len();
            deltas.push(
                self.buffer
                    .replace_range(change.start..end, &change.old_text),
            );
        }
        self.selection = Selection {
            anchor: self.buffer.clamp_byte(entry.before_selection.anchor),
            head: self.buffer.clamp_byte(entry.before_selection.head),
        };
        self.goal_column = None;
        self.current_revision = entry.revision_before;
        self.redo.push(entry);
        deltas
    }

    pub(super) fn redo(&mut self) -> Vec<EditDelta> {
        let Some(entry) = self.redo.pop() else {
            return Vec::new();
        };
        let mut deltas = Vec::with_capacity(entry.changes.len());
        for change in &entry.changes {
            let end = change.start + change.old_text.len();
            deltas.push(
                self.buffer
                    .replace_range(change.start..end, &change.new_text),
            );
        }
        self.selection = Selection {
            anchor: self.buffer.clamp_byte(entry.after_selection.anchor),
            head: self.buffer.clamp_byte(entry.after_selection.head),
        };
        self.goal_column = None;
        self.current_revision = entry.revision_after;
        self.undo.push(entry);
        deltas
    }

    pub(super) fn move_left(&mut self, extend: bool, word: bool) {
        self.goal_column = None;
        if !extend && !self.selection.is_empty() && !word {
            self.selection = Selection::caret(self.selection.start());
            return;
        }
        let target = if word {
            self.buffer.prev_word_byte(self.selection.head)
        } else {
            self.buffer.prev_char_byte(self.selection.head)
        };
        self.move_head_to(target, extend);
    }

    pub(super) fn move_right(&mut self, extend: bool, word: bool) {
        self.goal_column = None;
        if !extend && !self.selection.is_empty() && !word {
            self.selection = Selection::caret(self.selection.end());
            return;
        }
        let target = if word {
            self.buffer.next_word_byte(self.selection.head)
        } else {
            self.buffer.next_char_byte(self.selection.head)
        };
        self.move_head_to(target, extend);
    }

    pub(super) fn move_vertical(&mut self, line_delta: isize, extend: bool) {
        let (line_idx, col_byte) = self.buffer.byte_to_line_col(self.selection.head);
        let goal = self.goal_column.unwrap_or_else(|| {
            visual_column(self.buffer.line(line_idx), col_byte, self.indent.width)
        });
        let target_line = (line_idx as isize + line_delta)
            .clamp(0, (self.buffer.line_count().saturating_sub(1)) as isize)
            as usize;
        if target_line == line_idx {
            let edge = if line_delta < 0 {
                0
            } else {
                self.buffer.len_bytes()
            };
            self.move_head_to(edge, extend);
            self.goal_column = None;
            return;
        }
        let target_col =
            byte_for_visual_column(self.buffer.line(target_line), goal, self.indent.width);
        let target_byte = self.buffer.line_start_byte(target_line) + target_col;
        self.move_head_to(target_byte, extend);
        self.goal_column = Some(goal);
    }

    pub(super) fn move_home(&mut self, extend: bool, document: bool) {
        self.goal_column = None;
        if document {
            self.move_head_to(0, extend);
            return;
        }
        let (line_idx, col) = self.buffer.byte_to_line_col(self.selection.head);
        let line = self.buffer.line(line_idx);
        let first_non_ws = line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let target_col = if col == first_non_ws || first_non_ws == line.len() {
            0
        } else {
            first_non_ws
        };
        self.move_head_to(self.buffer.line_start_byte(line_idx) + target_col, extend);
    }

    pub(super) fn move_end(&mut self, extend: bool, document: bool) {
        self.goal_column = None;
        if document {
            self.move_head_to(self.buffer.len_bytes(), extend);
            return;
        }
        let (line_idx, _) = self.buffer.byte_to_line_col(self.selection.head);
        let end = self.buffer.line_byte_range(line_idx).end;
        self.move_head_to(end, extend);
    }

    pub(super) fn move_head_to(&mut self, byte: usize, extend: bool) {
        let byte = self.buffer.clamp_byte(byte);
        if extend {
            self.selection.head = byte;
        } else {
            self.selection = Selection::caret(byte);
        }
    }

    pub(super) fn selected_line_bounds(&self) -> (usize, usize) {
        let (first, _) = self.buffer.byte_to_line_col(self.selection.start());
        let (mut last, last_col) = self.buffer.byte_to_line_col(self.selection.end());
        if !self.selection.is_empty() && last > first && last_col == 0 {
            last -= 1;
        }
        (first, last)
    }

    /// Replace all `matches` (sorted ascending, non-overlapping) with `replacement`
    /// as a single atomic undo entry.
    pub(super) fn replace_all_matches(
        &mut self,
        matches: &[Range<usize>],
        replacement: &str,
    ) -> Vec<EditDelta> {
        if matches.is_empty() {
            return Vec::new();
        }
        let mut edits = Vec::with_capacity(matches.len());
        for m in matches.iter().rev() {
            edits.push((m.clone(), replacement.to_owned()));
        }
        let new_head = matches[0].start + replacement.len();
        self.apply_batch_edits(edits, Selection::caret(new_head))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_line_indexing_matches_linear_offsets_across_many_lines() {
        let text = (0..700)
            .map(|i| format!("line-{i}-😀"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut buffer = TextBuffer::from_str(&text);
        assert_eq!(buffer.line_count(), 700);
        assert_eq!(buffer.len_bytes(), text.len());

        let mut expected_start = 0usize;
        for i in 0..700 {
            assert_eq!(buffer.line_start_byte(i), expected_start);
            assert_eq!(buffer.byte_to_line_col(expected_start), (i, 0));
            let mid = expected_start + 5;
            assert_eq!(buffer.byte_to_line_col(mid), (i, 5));
            expected_start += buffer.line(i).len() + 1;
        }

        // Single-line fast edit in chunk 1 keeps later chunks exact.
        let line_300_start = buffer.line_start_byte(300);
        buffer.replace_range(line_300_start..line_300_start + 4, "UPDATED");
        assert_eq!(buffer.line(300), "UPDATED-300-😀");
        assert_eq!(
            buffer.line_start_byte(301),
            line_300_start + buffer.line(300).len() + 1
        );
        assert_eq!(buffer.len_bytes(), buffer.to_string_lossy_joined().len());
    }

    #[test]
    fn undo_redo_tracks_clean_revision_and_coalescing() {
        let mut doc = EditorDoc::new("hello", Some("rust"));
        assert!(!doc.is_dirty());
        doc.move_end(false, false);
        doc.insert_text("!", false);
        assert!(doc.is_dirty());
        assert_eq!(doc.buffer.to_string_lossy_joined(), "hello!");

        doc.undo();
        assert!(!doc.is_dirty());
        assert_eq!(doc.buffer.to_string_lossy_joined(), "hello");

        doc.redo();
        assert!(doc.is_dirty());
        assert_eq!(doc.buffer.to_string_lossy_joined(), "hello!");

        let saved_rev = doc.revision();
        doc.insert_text(" world", true);
        doc.mark_saved(saved_rev);
        assert!(doc.is_dirty());
        doc.undo();
        assert!(!doc.is_dirty());
        assert_eq!(doc.buffer.to_string_lossy_joined(), "hello!");
    }

    #[test]
    fn smart_home_indent_outdent_comment_move_and_duplicate() {
        let mut doc = EditorDoc::new("    fn a() {}\n    fn b() {}", Some("rust"));
        doc.set_cursor_position(Position {
            line: 0,
            character: 8,
        });
        doc.move_home(false, false);
        assert_eq!(
            doc.cursor_position(),
            Position {
                line: 0,
                character: 4
            }
        );
        doc.move_home(false, false);
        assert_eq!(
            doc.cursor_position(),
            Position {
                line: 0,
                character: 0
            }
        );

        doc.select_all();
        doc.indent_selection();
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "        fn a() {}\n        fn b() {}"
        );
        doc.outdent_selection();
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "    fn a() {}\n    fn b() {}"
        );

        doc.toggle_comment(Some("rust"));
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "    // fn a() {}\n    // fn b() {}"
        );
        doc.toggle_comment(Some("rust"));
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "    fn a() {}\n    fn b() {}"
        );

        doc.set_cursor_position(Position {
            line: 0,
            character: 4,
        });
        doc.move_lines(true);
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "    fn b() {}\n    fn a() {}"
        );
        doc.duplicate_selection_or_lines();
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "    fn b() {}\n    fn a() {}\n    fn a() {}"
        );
    }

    #[test]
    fn auto_indent_expands_brace_pairs_and_matches_brackets() {
        let mut doc = EditorDoc::new("fn main() {}", Some("rust"));
        doc.set_cursor_position(Position {
            line: 0,
            character: 11,
        });
        assert_eq!(
            doc.buffer.matching_bracket(doc.selection.head),
            Some((10, 11))
        );
        doc.insert_newline_auto_indent();
        assert_eq!(doc.buffer.to_string_lossy_joined(), "fn main() {\n    \n}");
        assert_eq!(
            doc.cursor_position(),
            Position {
                line: 1,
                character: 4,
            }
        );
    }

    #[test]
    fn search_supports_case_sensitivity_whole_word_and_replace_all() {
        let mut doc = EditorDoc::new("foo Foo foobar\nfoo", None);
        let insens = find_matches(&doc.buffer, "foo", false, false);
        assert_eq!(insens.len(), 4);
        let exact = find_matches(&doc.buffer, "foo", true, true);
        assert_eq!(exact.len(), 2);
        doc.replace_all_matches(&exact, "bar");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "bar Foo foobar\nbar");
        doc.undo();
        assert_eq!(doc.buffer.to_string_lossy_joined(), "foo Foo foobar\nfoo");
    }

    #[test]
    fn utf16_round_trips_with_surrogate_pairs() {
        let buffer = TextBuffer::from_str("a😀b\nc");
        let byte_b = "a😀".len();
        let u16_b = buffer.byte_to_utf16(byte_b);
        assert_eq!(u16_b, 3);
        assert_eq!(buffer.utf16_to_byte(u16_b), byte_b);
        let byte_c = "a😀b\n".len();
        assert_eq!(buffer.utf16_to_byte(buffer.byte_to_utf16(byte_c)), byte_c);
    }
}
