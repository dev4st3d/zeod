//! Plain-Rust Rope text buffer, selection, undo history, indentation, and search.

use std::borrow::Cow;
use std::ops::Range;
use std::time::{Duration, Instant};

use gpui_component::{Rope, RopeExt};

use crate::syntax::{CommentSyntax, language_spec};

const COALESCE_WINDOW: Duration = Duration::from_millis(450);
const MAX_HISTORY_ENTRIES: usize = 512;
const MAX_SEARCH_MATCHES: usize = 50_000;
const MAX_BRACKET_SCAN_BYTES: usize = 65_536;
const MAX_AUTO_PAIRS: usize = 64;
const MAX_QUOTE_SCAN_BYTES: usize = 4096;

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
    pub(super) start_line: usize,
    pub(super) old_end_line: usize,
    pub(super) new_end_line: usize,
}

impl EditDelta {
    pub(super) const fn noop(start: usize, line: usize) -> Self {
        Self {
            start,
            old_len: 0,
            new_len: 0,
            start_line: line,
            old_end_line: line,
            new_end_line: line,
        }
    }
    pub(super) const fn is_noop(self) -> bool {
        self.old_len == 0 && self.new_len == 0
    }
    pub(super) const fn is_single_line(self) -> bool {
        self.old_end_line == self.start_line && self.new_end_line == self.start_line
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IndentStyle {
    pub(super) use_tabs: bool,
    pub(super) width: usize,
}

impl IndentStyle {
    pub(super) fn default_for_language(language: Option<&str>) -> Self {
        language.and_then(language_spec).map_or(
            Self {
                use_tabs: false,
                width: 4,
            },
            |s| Self {
                use_tabs: s.use_tabs,
                width: s.tab_width,
            },
        )
    }

    pub(super) fn detect(buffer: &TextBuffer, language: Option<&str>) -> Self {
        let (mut tabs, mut spaces_lines, mut diff2, mut diff4, mut prev) = (0, 0, 0, 0, 0usize);
        for slice in buffer.rope.iter_lines().take(500) {
            let line = Cow::from(slice);
            if line.trim().is_empty() {
                continue;
            }
            if line.starts_with('\t') {
                tabs += 1;
                prev = 0;
                continue;
            }
            let spaces = line.bytes().take_while(|&b| b == b' ').count();
            if spaces > 0 {
                spaces_lines += 1;
                let d = spaces.abs_diff(prev);
                if d == 2 || (d != 4 && spaces % 4 != 0 && spaces % 2 == 0) {
                    diff2 += 1;
                } else if d == 4 || spaces % 4 == 0 {
                    diff4 += 1;
                }
            }
            prev = spaces;
        }
        if tabs == 0 && spaces_lines == 0 {
            Self::default_for_language(language)
        } else if tabs > spaces_lines {
            Self {
                use_tabs: true,
                width: 4,
            }
        } else {
            Self {
                use_tabs: false,
                width: if diff2 > diff4 { 2 } else { 4 },
            }
        }
    }

    pub(super) fn unit(self) -> Cow<'static, str> {
        match (self.use_tabs, self.width) {
            (true, _) => Cow::Borrowed("\t"),
            (false, 2) => Cow::Borrowed("  "),
            (false, 4) => Cow::Borrowed("    "),
            (false, w) => Cow::Owned(" ".repeat(w)),
        }
    }

    pub(super) fn label(self) -> Cow<'static, str> {
        match (self.use_tabs, self.width) {
            (true, 4) => Cow::Borrowed("Tabs: 4"),
            (false, 2) => Cow::Borrowed("Spaces: 2"),
            (false, 4) => Cow::Borrowed("Spaces: 4"),
            (true, w) => Cow::Owned(format!("Tabs: {w}")),
            (false, w) => Cow::Owned(format!("Spaces: {w}")),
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

fn leading_ws_bytes(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count()
}

fn inside_line_quote(chars: impl Iterator<Item = char>) -> bool {
    let (mut quote, mut escaped, mut previous, mut prev_was_alnum) = (None, false, None, false);
    let mut chars = chars.peekable();
    while let Some(c) = chars.next() {
        if escaped {
            escaped = false;
        } else if c == '\\' && quote.is_some() {
            escaped = true;
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none()
            && matches!(c, '\'' | '"' | '`')
            && !(c == '\''
                && (matches!(previous, Some('&' | '<'))
                    || previous.is_some_and(|p: char| p.is_alphanumeric())
                        && (chars.peek().is_some_and(|p| p.is_alphanumeric()) || prev_was_alnum)))
        {
            quote = Some(c);
        }
        prev_was_alnum = previous.is_some_and(|p: char| p.is_alphanumeric());
        previous = Some(c);
    }
    quote.is_some()
}

fn normalize_crlf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

#[derive(Clone, Copy, Debug)]
struct AutoPair {
    open: usize,
    close: usize,
    closer: char,
}

/// Rope-backed UTF-8 text buffer with O(log N) edits, line/UTF-16 indexing,
/// and O(1) structural cloning for background syntax parsing.
#[derive(Clone, Debug)]
pub(super) struct TextBuffer {
    rope: Rope,
    version: u64,
    auto_pairs: Vec<AutoPair>,
}

impl TextBuffer {
    pub(super) fn from_str(text: &str) -> Self {
        Self {
            rope: Rope::from_str(&normalize_crlf(text)),
            version: 0,
            auto_pairs: Vec::new(),
        }
    }
    pub(super) fn rope(&self) -> &Rope {
        &self.rope
    }
    pub(super) fn version(&self) -> u64 {
        self.version
    }
    pub(super) fn line_count(&self) -> usize {
        self.rope.lines_len()
    }
    pub(super) fn len_bytes(&self) -> usize {
        self.rope.len()
    }
    pub(super) fn line(&self, index: usize) -> Cow<'_, str> {
        Cow::from(self.rope.slice_line(index))
    }
    pub(super) fn line_len(&self, index: usize) -> usize {
        self.rope.line_len(index)
    }
    pub(super) fn to_string_lossy_joined(&self) -> String {
        self.rope.to_string()
    }
    pub(super) fn line_start_byte(&self, line_idx: usize) -> usize {
        self.rope
            .line_start_offset(line_idx.min(self.line_count().saturating_sub(1)))
    }
    pub(super) fn line_byte_range(&self, line_idx: usize) -> Range<usize> {
        let start = self.line_start_byte(line_idx);
        start..start + self.line_len(line_idx)
    }
    pub(super) fn line_full_range(&self, line_idx: usize) -> Range<usize> {
        let idx = line_idx.min(self.line_count().saturating_sub(1));
        let start = self.rope.line_start_offset(idx);
        start..start + self.rope.line_len(idx) + usize::from(idx + 1 < self.line_count())
    }
    pub(super) fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        let p = self.rope.offset_to_point(byte.min(self.rope.len()));
        (p.row, p.column)
    }
    pub(super) fn clamp_byte(&self, byte: usize) -> usize {
        self.rope.floor_char_boundary(byte.min(self.rope.len()))
    }
    pub(super) fn slice_to_string(&self, range: Range<usize>) -> String {
        let s = self.clamp_byte(range.start);
        let e = self.clamp_byte(range.end.max(s));
        if s == e {
            String::new()
        } else {
            self.rope.slice(s..e).to_string()
        }
    }

    #[cfg(test)]
    pub(super) fn replace_range(&mut self, range: Range<usize>, replacement: &str) -> EditDelta {
        self.replace_normalized(range.start, range.end, &normalize_crlf(replacement))
    }

    fn replace_normalized(&mut self, start: usize, end: usize, normalized: &str) -> EditDelta {
        let start = self.clamp_byte(start);
        let end = self.clamp_byte(end.max(start));
        let (old_len, new_len) = (end - start, normalized.len());
        let start_line = self.byte_to_line_col(start).0;
        if old_len == 0 && new_len == 0 {
            return EditDelta::noop(start, start_line);
        }
        let old_end_line = if old_len == 0 {
            start_line
        } else {
            self.byte_to_line_col(end).0
        };
        // Marks follow the actual delimiter bytes. Replacing either delimiter
        // invalidates the pair, even when the replacement happens to match it.
        let shift = |offset: usize| {
            if offset < start {
                Some(offset)
            } else if offset >= end {
                Some(offset - old_len + new_len)
            } else {
                None
            }
        };
        self.auto_pairs.retain_mut(|pair| {
            let (Some(open), Some(close)) = (shift(pair.open), shift(pair.close)) else {
                return false;
            };
            (pair.open, pair.close) = (open, close);
            true
        });
        self.rope.replace(start..end, normalized);
        let new_end_line = if normalized.contains('\n') {
            self.byte_to_line_col(start + new_len).0
        } else {
            start_line
        };
        self.version = self.version.wrapping_add(1);
        EditDelta {
            start,
            old_len,
            new_len,
            start_line,
            old_end_line,
            new_end_line,
        }
    }

    pub(super) fn prev_char_byte(&self, byte: usize) -> usize {
        let b = self.clamp_byte(byte);
        if b == 0 {
            0
        } else {
            self.rope
                .chars_at(b)
                .reversed()
                .next()
                .map_or(0, |c| b - c.len_utf8())
        }
    }

    pub(super) fn next_char_byte(&self, byte: usize) -> usize {
        let b = self.clamp_byte(byte);
        if b >= self.rope.len() {
            self.rope.len()
        } else {
            self.rope
                .chars_at(b)
                .next()
                .map_or(self.rope.len(), |c| b + c.len_utf8())
        }
    }

    pub(super) fn prev_word_byte(&self, byte: usize) -> usize {
        let (line_idx, col) = self.byte_to_line_col(byte);
        if col == 0 {
            return if line_idx > 0 {
                self.line_byte_range(line_idx - 1).end
            } else {
                0
            };
        }
        let line = self.line(line_idx);
        let mut iter = line[..col].char_indices().rev().peekable();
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
        let line = self.line(line_idx);
        if col >= line.len() {
            return if line_idx + 1 < self.line_count() {
                self.line_start_byte(line_idx + 1)
            } else {
                self.len_bytes()
            };
        }
        let mut iter = line[col..].char_indices().peekable();
        let Some(&(_, first)) = iter.peek() else {
            return self.line_start_byte(line_idx) + line.len();
        };
        let mut end = 0usize;
        let step_class =
            |iter: &mut std::iter::Peekable<std::str::CharIndices<'_>>, target, end: &mut usize| {
                while let Some(&(idx, ch)) = iter.peek() {
                    if char_class(ch) != target {
                        break;
                    }
                    *end = idx + ch.len_utf8();
                    iter.next();
                }
            };
        let target = char_class(first);
        step_class(&mut iter, target, &mut end);
        if target == CharClass::Whitespace
            && let Some(&(_, next)) = iter.peek()
        {
            step_class(&mut iter, char_class(next), &mut end);
        }
        self.line_start_byte(line_idx) + col + end
    }

    pub(super) fn word_range_at(&self, byte: usize) -> Range<usize> {
        let (line_idx, col) = self.byte_to_line_col(byte);
        let (line, line_start) = (self.line(line_idx), self.line_start_byte(line_idx));
        if line.is_empty() {
            return line_start..line_start;
        }
        let probe = if col < line.len() {
            col
        } else {
            line.char_indices().next_back().map_or(0, |(i, _)| i)
        };
        let Some(ch) = line[probe..].chars().next() else {
            return line_start + col..line_start + col;
        };
        let target = char_class(ch);
        let start = line[..probe]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| char_class(c) == target)
            .last()
            .map_or(probe, |(i, _)| i);
        let mut end = probe + ch.len_utf8();
        for (rel, next) in line[end..].char_indices() {
            if char_class(next) != target {
                break;
            }
            end = probe + ch.len_utf8() + rel + next.len_utf8();
        }
        line_start + start..line_start + end
    }

    pub(super) fn byte_to_position(&self, byte: usize) -> Position {
        let (line_idx, col_byte) = self.byte_to_line_col(byte);
        Position {
            line: line_idx as u32,
            character: self.line(line_idx)[..col_byte].chars().count() as u32,
        }
    }

    pub(super) fn position_to_byte(&self, position: Position) -> usize {
        let line_idx = (position.line as usize).min(self.line_count().saturating_sub(1));
        let line = self.line(line_idx);
        let col_byte = line
            .char_indices()
            .nth(position.character as usize)
            .map_or(line.len(), |(i, _)| i);
        self.rope.line_start_offset(line_idx) + col_byte
    }

    pub(super) fn byte_to_utf16(&self, byte: usize) -> usize {
        self.rope.offset_to_offset_utf16(self.clamp_byte(byte))
    }
    pub(super) fn utf16_to_byte(&self, target_utf16: usize) -> usize {
        self.rope.offset_utf16_to_offset(target_utf16)
    }

    pub(super) fn matching_bracket(&self, cursor_byte: usize) -> Option<(usize, usize)> {
        let try_at = |origin: usize| -> Option<(usize, usize)> {
            let ch = self.rope.char_at(origin)?;
            let (open, close, forward) = bracket_pair(ch)?;
            if forward {
                scan_bracket(
                    self.rope.chars_at(origin + ch.len_utf8()),
                    origin + ch.len_utf8(),
                    open,
                    close,
                    true,
                )
                .map(|p| (origin, p))
            } else {
                scan_bracket(
                    self.rope.chars_at(origin).reversed(),
                    origin,
                    close,
                    open,
                    false,
                )
                .map(|p| (p, origin))
            }
        };
        let c = self.clamp_byte(cursor_byte);
        (c > 0)
            .then(|| try_at(self.prev_char_byte(c)))
            .flatten()
            .or_else(|| try_at(c))
    }

    pub(super) fn count_chars_in_range(&self, range: Range<usize>) -> usize {
        let s = self.clamp_byte(range.start);
        let e = self.clamp_byte(range.end.max(s));
        if s == e {
            0
        } else {
            self.rope
                .slice(s..e)
                .chunks()
                .map(|c| c.chars().count())
                .sum()
        }
    }
}

fn scan_bracket(
    chars: impl Iterator<Item = char>,
    mut pos: usize,
    same: char,
    match_ch: char,
    forward: bool,
) -> Option<usize> {
    let (mut depth, mut scanned) = (1usize, 0usize);
    for c in chars {
        let len = c.len_utf8();
        if !forward {
            pos -= len;
        }
        if c == same {
            depth += 1;
        } else if c == match_ch {
            depth -= 1;
            if depth == 0 {
                return Some(pos);
            }
        }
        if forward {
            pos += len;
        }
        scanned += len;
        if scanned >= MAX_BRACKET_SCAN_BYTES {
            break;
        }
    }
    None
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

pub(super) fn expand_tabs(line: &str, tab_width: usize) -> (Cow<'_, str>, Option<Vec<usize>>) {
    let tw = tab_width.max(1);
    if !line.contains('\t') {
        return (Cow::Borrowed(line), None);
    }
    let (mut out, mut map, mut col) = (
        String::with_capacity(line.len() + 16),
        vec![0usize; line.len() + 1],
        0usize,
    );
    for (byte_idx, ch) in line.char_indices() {
        map[byte_idx..byte_idx + ch.len_utf8()].fill(out.len());
        if ch == '\t' {
            let spaces = tw - (col % tw);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    map[line.len()] = out.len();
    (Cow::Owned(out), Some(map))
}

#[inline]
pub(super) fn map_orig_to_exp(map: Option<&[usize]>, orig_byte: usize) -> usize {
    map.map_or(orig_byte, |m| m[orig_byte.min(m.len().saturating_sub(1))])
}

pub(super) fn expanded_byte_to_original(
    line: &str,
    map: Option<&[usize]>,
    expanded_byte: usize,
) -> usize {
    let Some(map) = map else {
        return clamp_char_boundary_floor(line, expanded_byte);
    };
    let upper = clamp_char_boundary_ceil(
        line,
        map.partition_point(|&e| e < expanded_byte).min(line.len()),
    );
    let lower = if upper > 0 {
        line[..upper]
            .char_indices()
            .next_back()
            .map_or(0, |(p, _)| p)
    } else {
        0
    };
    if map[upper].abs_diff(expanded_byte) <= map[lower].abs_diff(expanded_byte) {
        upper
    } else {
        lower
    }
}

pub(super) fn visual_column(line: &str, col_byte: usize, tab_width: usize) -> usize {
    let tw = tab_width.max(1);
    line[..clamp_char_boundary_floor(line, col_byte)]
        .chars()
        .fold(0usize, |col, ch| {
            col + if ch == '\t' { tw - (col % tw) } else { 1 }
        })
}

pub(super) fn byte_for_visual_column(line: &str, target_col: usize, tab_width: usize) -> usize {
    let (tw, mut col) = (tab_width.max(1), 0usize);
    for (byte_idx, ch) in line.char_indices() {
        let w = if ch == '\t' { tw - (col % tw) } else { 1 };
        if col + w > target_col {
            return if target_col - col < (col + w) - target_col {
                byte_idx
            } else {
                byte_idx + ch.len_utf8()
            };
        }
        col += w;
    }
    line.len()
}

enum PreparedQuery<'a> {
    Exact(&'a str),
    AsciiLower(Vec<u8>),
    UnicodeLower(Vec<char>),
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
    let prepared = if case_sensitive {
        PreparedQuery::Exact(query)
    } else if query.is_ascii() {
        PreparedQuery::AsciiLower(query.bytes().map(|b| b.to_ascii_lowercase()).collect())
    } else {
        PreparedQuery::UnicodeLower(query.chars().flat_map(char::to_lowercase).collect())
    };
    let (mut matches, mut lower_scratch) = (Vec::new(), Vec::new());
    if query.contains('\n') {
        collect_line_matches(
            &buffer.to_string_lossy_joined(),
            0,
            &prepared,
            whole_word,
            &mut lower_scratch,
            &mut matches,
        );
        return matches;
    }
    let mut line_start = 0usize;
    for slice in buffer.rope.iter_lines() {
        let line = Cow::from(slice);
        collect_line_matches(
            &line,
            line_start,
            &prepared,
            whole_word,
            &mut lower_scratch,
            &mut matches,
        );
        if matches.len() >= MAX_SEARCH_MATCHES {
            break;
        }
        line_start += line.len() + 1;
    }
    matches
}

fn push_match(
    haystack: &str,
    base: usize,
    start: usize,
    end: usize,
    whole_word: bool,
    out: &mut Vec<Range<usize>>,
) -> bool {
    if whole_word
        && !(haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| char_class(c) != CharClass::Word)
            && haystack[end..]
                .chars()
                .next()
                .is_none_or(|c| char_class(c) != CharClass::Word))
    {
        return false;
    }
    out.push(base + start..base + end);
    true
}

fn collect_line_matches(
    haystack: &str,
    base: usize,
    prepared: &PreparedQuery<'_>,
    whole_word: bool,
    lower_scratch: &mut Vec<(char, usize, usize)>,
    out: &mut Vec<Range<usize>>,
) {
    match prepared {
        PreparedQuery::Exact(q) if haystack.len() >= q.len() => {
            let (step, mut cur) = (q.chars().next().map_or(1, char::len_utf8), 0usize);
            while let Some(rel) = haystack[cur..].find(q) {
                let (s, e) = (cur + rel, cur + rel + q.len());
                if push_match(haystack, base, s, e, whole_word, out) {
                    if out.len() >= MAX_SEARCH_MATCHES {
                        return;
                    }
                    cur = e;
                } else {
                    cur = s + step;
                }
            }
        }
        PreparedQuery::AsciiLower(needle) if haystack.len() >= needle.len() => {
            let (bytes, nlen, first, mut i) =
                (haystack.as_bytes(), needle.len(), needle[0], 0usize);
            while i + nlen <= bytes.len() {
                if bytes[i].to_ascii_lowercase() == first
                    && bytes[i..i + nlen]
                        .iter()
                        .zip(needle)
                        .all(|(h, n)| h.to_ascii_lowercase() == *n)
                    && push_match(haystack, base, i, i + nlen, whole_word, out)
                {
                    if out.len() >= MAX_SEARCH_MATCHES {
                        return;
                    }
                    i += nlen;
                    continue;
                }
                i += 1;
            }
        }
        PreparedQuery::UnicodeLower(needle) => {
            lower_scratch.clear();
            for (b, ch) in haystack.char_indices() {
                let e = b + ch.len_utf8();
                for lc in ch.to_lowercase() {
                    lower_scratch.push((lc, b, e));
                }
            }
            let (nlen, mut i) = (needle.len(), 0usize);
            while i + nlen <= lower_scratch.len() {
                if lower_scratch[i..i + nlen]
                    .iter()
                    .zip(needle)
                    .all(|((c, _, _), n)| c == n)
                    && push_match(
                        haystack,
                        base,
                        lower_scratch[i].1,
                        lower_scratch[i + nlen - 1].2,
                        whole_word,
                        out,
                    )
                {
                    if out.len() >= MAX_SEARCH_MATCHES {
                        return;
                    }
                    i += nlen;
                    continue;
                }
                i += 1;
            }
        }
        _ => {}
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
        self.current_revision = self.bump_revision();
        self.saved_revision = Some(self.current_revision);
        self.in_flight_save_revision = None;
    }

    fn bump_revision(&mut self) -> u64 {
        let rev = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1);
        rev
    }

    pub(super) fn revision(&self) -> u64 {
        self.current_revision
    }
    pub(super) fn begin_save(&mut self, rev: u64) {
        self.in_flight_save_revision = Some(rev);
    }
    pub(super) fn finish_save(&mut self, saved: Option<u64>) {
        self.in_flight_save_revision = None;
        if let Some(rev) = saved {
            self.saved_revision = Some(rev);
        }
    }
    pub(super) fn mark_saved(&mut self, rev: u64) {
        self.finish_save(Some(rev));
    }
    pub(super) fn is_dirty(&self) -> bool {
        self.saved_revision != Some(self.current_revision)
    }
    pub(super) fn cursor_position(&self) -> Position {
        self.buffer.byte_to_position(self.selection.head)
    }
    pub(super) fn set_cursor_position(&mut self, pos: Position) {
        self.selection = Selection::caret(self.buffer.position_to_byte(pos));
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
        let r = self
            .buffer
            .line_full_range(self.buffer.byte_to_line_col(self.selection.head).0);
        self.selection = Selection {
            anchor: r.start,
            head: r.end,
        };
        self.goal_column = None;
    }
    pub(super) fn collapse_selection(&mut self) {
        self.selection = Selection::caret(self.selection.head);
        self.goal_column = None;
    }
    fn clamp_selection(&self, s: Selection) -> Selection {
        Selection {
            anchor: self.buffer.clamp_byte(s.anchor),
            head: self.buffer.clamp_byte(s.head),
        }
    }

    fn push_undo(
        &mut self,
        changes: Vec<TextChange>,
        before_selection: Selection,
        kind: EditKind,
        timestamp: Instant,
    ) {
        let (revision_before, revision_after) = (self.current_revision, self.bump_revision());
        self.current_revision = revision_after;
        self.undo.push(UndoEntry {
            changes,
            before_selection,
            after_selection: self.selection,
            kind,
            timestamp,
            revision_before,
            revision_after,
        });
        if self.undo.len() > MAX_HISTORY_ENTRIES {
            let overflow = self.undo.len() - MAX_HISTORY_ENTRIES;
            self.undo.drain(0..overflow);
        }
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
        let new_text = normalize_crlf(replacement);
        if old_text == new_text.as_ref() {
            self.selection = self.clamp_selection(after_selection);
            return EditDelta::noop(start, self.buffer.byte_to_line_col(start).0);
        }

        let before_selection = self.selection;
        let delta = self.buffer.replace_normalized(start, end, &new_text);
        self.selection = self.clamp_selection(after_selection);
        self.goal_column = None;
        self.redo.clear();

        let now = Instant::now();
        let can_coalesce = !force_new_group
            && kind != EditKind::Other
            && self.saved_revision != Some(self.current_revision)
            && self.in_flight_save_revision != Some(self.current_revision)
            && self.undo.last().is_some_and(|last| {
                last.kind == kind
                    && now.duration_since(last.timestamp) <= COALESCE_WINDOW
                    && last.changes.len() == 1
                    && match kind {
                        EditKind::Insert => {
                            old_text.is_empty()
                                && !new_text.contains('\n')
                                && new_text.len() <= 4
                                && start == last.changes[0].start + last.changes[0].new_text.len()
                        }
                        EditKind::DeleteBack => {
                            new_text.is_empty()
                                && last.changes[0].new_text.is_empty()
                                && !old_text.contains('\n')
                                && old_text.len() <= 4
                                && end == last.changes[0].start
                        }
                        EditKind::DeleteForward => {
                            new_text.is_empty()
                                && last.changes[0].new_text.is_empty()
                                && !old_text.contains('\n')
                                && old_text.len() <= 4
                                && start == last.changes[0].start
                        }
                        EditKind::Other => false,
                    }
            });

        if can_coalesce && !self.undo.is_empty() {
            let rev = self.bump_revision();
            self.current_revision = rev;
            let last = self.undo.last_mut().expect("checked non-empty");
            let prev = &mut last.changes[0];
            match kind {
                EditKind::Insert => prev.new_text.push_str(&new_text),
                EditKind::DeleteBack => {
                    prev.start = start;
                    prev.old_text.insert_str(0, &old_text);
                }
                EditKind::DeleteForward => prev.old_text.push_str(&old_text),
                EditKind::Other => {}
            }
            last.after_selection = self.selection;
            last.timestamp = now;
            last.revision_after = rev;
            return delta;
        }
        self.push_undo(
            vec![TextChange {
                start,
                old_text,
                new_text: new_text.into_owned(),
            }],
            before_selection,
            kind,
            now,
        );
        delta
    }

    pub(super) fn apply_batch_edits(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        after_selection: Selection,
    ) -> Vec<EditDelta> {
        let before_selection = self.selection;
        let (mut changes, mut deltas) = (
            Vec::with_capacity(edits.len()),
            Vec::with_capacity(edits.len()),
        );
        for (range, replacement) in edits {
            let start = self.buffer.clamp_byte(range.start);
            let end = self.buffer.clamp_byte(range.end.max(start));
            let old_text = self.buffer.slice_to_string(start..end);
            let new_text = normalize_crlf(&replacement).into_owned();
            if old_text != new_text {
                deltas.push(self.buffer.replace_normalized(start, end, &new_text));
                changes.push(TextChange {
                    start,
                    old_text,
                    new_text,
                });
            }
        }
        if !changes.is_empty() {
            self.selection = self.clamp_selection(after_selection);
            self.goal_column = None;
            self.redo.clear();
            self.push_undo(changes, before_selection, EditKind::Other, Instant::now());
        }
        deltas
    }

    /// Apply pairing only for directly typed delimiters, never for paste or
    /// IME replacements. Existing, untracked closers are ordinary file text.
    pub(super) fn type_delimiter(&mut self, text: &str) -> Option<Vec<EditDelta>> {
        let [typed @ (b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'\'' | b'"' | b'`')] =
            text.as_bytes()
        else {
            return None;
        };
        let typed = char::from(*typed);
        let range = self.selection.range();
        let caret = range.start;
        let quote = matches!(typed, '\'' | '"' | '`');
        let escaped = quote
            && self
                .buffer
                .rope
                .chars_at(caret)
                .reversed()
                .take_while(|&c| c == '\\')
                .count()
                % 2
                != 0;

        if range.is_empty()
            && !escaped
            && let Some(index) = self
                .buffer
                .auto_pairs
                .iter()
                .position(|p| p.close == caret && p.closer == typed)
        {
            self.buffer.auto_pairs.remove(index);
            self.selection = Selection::caret(caret + 1);
            self.goal_column = None;
            return Some(Vec::new());
        }

        let close = match typed {
            '(' => ')',
            '[' => ']',
            '{' => '}',
            '\'' | '"' | '`' => typed,
            _ => return None,
        };
        if range.is_empty() {
            let next = self.buffer.rope.char_at(caret);
            let previous = self.buffer.rope.chars_at(caret).reversed().next();
            let existing_quote = if quote {
                let (line, col) = self.buffer.byte_to_line_col(caret);
                col > MAX_QUOTE_SCAN_BYTES
                    || inside_line_quote(
                        self.buffer
                            .rope
                            .slice(self.buffer.line_start_byte(line)..caret)
                            .chars(),
                    )
            } else {
                false
            };
            // Avoid pairing into a word, and preserve apostrophes, Rust
            // lifetimes, triple quotes/backticks, and escaped/closing quotes.
            if next.is_some_and(|c| {
                !c.is_whitespace()
                    && !matches!(c, ')' | ']' | '}' | ',' | ';' | ':' | '\'' | '"' | '`')
            }) || (quote
                && (escaped
                    || existing_quote
                    || next == Some(typed)
                    || previous == Some(typed)
                    || (typed == '\'' && matches!(previous, Some('&' | '<')))
                    || previous.is_some_and(|c| c.is_alphanumeric() || c == '_')))
            {
                return None;
            }
        }

        let (deltas, closer_at) = if range.is_empty() {
            let pair = format!("{typed}{close}");
            (
                vec![self.record_single_edit(
                    range,
                    &pair,
                    Selection::caret(caret + 1),
                    EditKind::Other,
                    true,
                )],
                caret + 1,
            )
        } else {
            let after = Selection {
                anchor: self.selection.anchor + 1,
                head: self.selection.head + 1,
            };
            let end = range.end;
            (
                self.apply_batch_edits(
                    vec![
                        (end..end, close.to_string()),
                        (caret..caret, typed.to_string()),
                    ],
                    after,
                ),
                end + 1,
            )
        };
        // Bound the transient metadata; it is never saved to disk.
        if self.buffer.auto_pairs.len() == MAX_AUTO_PAIRS {
            self.buffer.auto_pairs.remove(0);
        }
        self.buffer.auto_pairs.push(AutoPair {
            open: caret,
            close: closer_at,
            closer: close,
        });
        Some(deltas)
    }

    pub(super) fn insert_text(&mut self, text: &str, force_new_group: bool) -> EditDelta {
        let (range, norm) = (self.selection.range(), normalize_crlf(text));
        let kind = if !force_new_group && !norm.contains('\n') && norm.len() <= 4 {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.record_single_edit(
            range.clone(),
            &norm,
            Selection::caret(range.start + norm.len()),
            kind,
            force_new_group,
        )
    }

    pub(super) fn replace_range_for_ime(&mut self, range: Range<usize>, text: &str) -> EditDelta {
        let (norm, start) = (normalize_crlf(text), self.buffer.clamp_byte(range.start));
        let kind = if !norm.contains('\n') && norm.len() <= 4 {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.record_single_edit(
            range,
            &norm,
            Selection::caret(start + norm.len()),
            kind,
            false,
        )
    }

    pub(super) fn insert_newline_auto_indent(&mut self) -> EditDelta {
        let range = self.selection.range();
        let (line_idx, col) = self.buffer.byte_to_line_col(range.start);
        let line = self.buffer.line(line_idx);
        let ws = leading_ws_bytes(&line);
        let (leading, before, after) = (
            &line[..ws],
            line[..col].trim_end(),
            if range.is_empty() {
                line[col..].trim_start()
            } else {
                ""
            },
        );
        let unit = self.indent.unit();
        let closes_pair = matches!(
            (before.chars().next_back(), after.chars().next()),
            (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
        );
        let (inserted, caret) = if closes_pair {
            let inner = format!("{leading}{unit}");
            (
                format!("\n{inner}\n{leading}"),
                range.start + 1 + inner.len(),
            )
        } else if before.ends_with(['{', '[', '(', ':']) {
            let s = format!("\n{leading}{unit}");
            let len = s.len();
            (s, range.start + len)
        } else {
            let s = format!("\n{}", &leading[..ws.min(col)]);
            let len = s.len();
            (s, range.start + len)
        };
        drop(line);
        self.record_single_edit(
            range,
            &inserted,
            Selection::caret(caret),
            EditKind::Other,
            true,
        )
    }

    fn delete_or(
        &mut self,
        span_fn: impl FnOnce(&Self) -> Option<(usize, usize, EditKind, bool)>,
    ) -> EditDelta {
        if !self.selection.is_empty() {
            let r = self.selection.range();
            return self.record_single_edit(
                r.clone(),
                "",
                Selection::caret(r.start),
                EditKind::Other,
                true,
            );
        }
        match span_fn(self) {
            Some((s, e, kind, force)) => {
                self.record_single_edit(s..e, "", Selection::caret(s), kind, force)
            }
            None => EditDelta::noop(
                self.selection.head,
                self.buffer.byte_to_line_col(self.selection.head).0,
            ),
        }
    }

    pub(super) fn backspace(&mut self) -> EditDelta {
        self.delete_or(|doc| {
            let head = doc.selection.head;
            if head == 0 {
                return None;
            }
            if doc
                .buffer
                .auto_pairs
                .iter()
                .any(|pair| pair.open + 1 == head && pair.close == head)
            {
                return Some((head - 1, head + 1, EditKind::Other, true));
            }
            let (line_idx, col) = doc.buffer.byte_to_line_col(head);
            let start = if !doc.indent.use_tabs
                && col > 0
                && doc.buffer.line(line_idx)[..col].bytes().all(|b| b == b' ')
            {
                let step = col % doc.indent.width;
                head.saturating_sub((if step == 0 { doc.indent.width } else { step }).min(col))
            } else {
                doc.buffer.prev_char_byte(head)
            };
            Some((
                start,
                head,
                if head - start <= 4 {
                    EditKind::DeleteBack
                } else {
                    EditKind::Other
                },
                false,
            ))
        })
    }

    pub(super) fn delete_forward(&mut self) -> EditDelta {
        self.delete_or(|doc| {
            let head = doc.selection.head;
            (head < doc.buffer.len_bytes()).then(|| {
                (
                    head,
                    doc.buffer.next_char_byte(head),
                    EditKind::DeleteForward,
                    false,
                )
            })
        })
    }

    pub(super) fn delete_word_left(&mut self) -> EditDelta {
        self.delete_or(|doc| {
            Some((
                doc.buffer.prev_word_byte(doc.selection.head),
                doc.selection.head,
                EditKind::Other,
                true,
            ))
        })
    }

    pub(super) fn delete_word_right(&mut self) -> EditDelta {
        self.delete_or(|doc| {
            Some((
                doc.selection.head,
                doc.buffer.next_word_byte(doc.selection.head),
                EditKind::Other,
                true,
            ))
        })
    }

    pub(super) fn delete_lines(&mut self) -> EditDelta {
        let ((first, last), count) = (self.selected_line_bounds(), self.buffer.line_count());
        let start =
            self.buffer.line_start_byte(first) - usize::from(first > 0 && last + 1 == count);
        let end = if last + 1 < count {
            self.buffer.line_start_byte(last + 1)
        } else {
            self.buffer.len_bytes()
        };
        let target_line = first.min(count.saturating_sub(last - first + 2));
        let delta = self.record_single_edit(
            start..end,
            "",
            Selection::caret(start),
            EditKind::Other,
            true,
        );
        self.selection = Selection::caret(
            self.buffer
                .line_start_byte(target_line.min(self.buffer.line_count() - 1)),
        );
        if let Some(entry) = self.undo.last_mut() {
            entry.after_selection = self.selection;
        }
        delta
    }

    fn edit_selected_lines(
        &mut self,
        first_line: usize,
        last_line: usize,
        mut make_edit: impl FnMut(usize, &str) -> Option<(usize, usize, Cow<'static, str>)>,
    ) -> Vec<EditDelta> {
        let (old_sel, mut a_delta, mut h_delta, mut edits) =
            (self.selection, 0isize, 0isize, Vec::new());
        for line_idx in (first_line..=last_line).rev() {
            let line = self.buffer.line(line_idx);
            let Some((col, rem, ins)) = make_edit(line_idx, &line) else {
                continue;
            };
            let pos = self.buffer.line_start_byte(line_idx) + col;
            if rem > 0 {
                if old_sel.anchor > pos {
                    a_delta -= rem.min(old_sel.anchor - pos) as isize;
                }
                if old_sel.head > pos {
                    h_delta -= rem.min(old_sel.head - pos) as isize;
                }
            }
            if !ins.is_empty() {
                if old_sel.anchor >= pos {
                    a_delta += ins.len() as isize;
                }
                if old_sel.head >= pos {
                    h_delta += ins.len() as isize;
                }
            }
            edits.push((pos..pos + rem, ins.into_owned()));
        }
        let after = Selection {
            anchor: (old_sel.anchor as isize + a_delta).max(0) as usize,
            head: (old_sel.head as isize + h_delta).max(0) as usize,
        };
        self.apply_batch_edits(edits, after)
    }

    pub(super) fn indent_selection(&mut self) -> Vec<EditDelta> {
        let (first, last) = self.selected_line_bounds();
        let whole_line = !self.selection.is_empty() && first == last && {
            let lr = self.buffer.line_byte_range(first);
            self.selection.start() == lr.start && self.selection.end() >= lr.end
        };
        if (self.selection.is_empty() || first == last) && !whole_line {
            let text = if self.indent.use_tabs {
                Cow::Borrowed("\t")
            } else {
                let (li, col) = self.buffer.byte_to_line_col(self.selection.start());
                let vis = visual_column(&self.buffer.line(li), col, self.indent.width);
                Cow::Owned(" ".repeat(self.indent.width - (vis % self.indent.width)))
            };
            return vec![self.insert_text(&text, true)];
        }
        let unit = self.indent.unit();
        self.edit_selected_lines(first, last, |_, line| {
            (!(line.is_empty() && first != last)).then(|| (0, 0, unit.clone()))
        })
    }

    pub(super) fn outdent_selection(&mut self) -> Vec<EditDelta> {
        let ((first, last), width) = (self.selected_line_bounds(), self.indent.width);
        self.edit_selected_lines(first, last, |_, line| {
            let n = if line.starts_with('\t') {
                1
            } else {
                line.bytes().take(width).take_while(|&b| b == b' ').count()
            };
            (n > 0).then_some((0, n, Cow::Borrowed("")))
        })
    }

    pub(super) fn toggle_comment(&mut self, language: Option<&str>) -> Vec<EditDelta> {
        let Some(syntax) = language.and_then(language_spec).and_then(|s| s.comment) else {
            return Vec::new();
        };
        let (first, last) = self.selected_line_bounds();
        match syntax {
            CommentSyntax::Line(prefix) => {
                let (mut min_indent, mut all_commented, mut has_non_empty) =
                    (usize::MAX, true, false);
                for li in first..=last {
                    let line = self.buffer.line(li);
                    if line.trim().is_empty() {
                        continue;
                    }
                    has_non_empty = true;
                    let indent = leading_ws_bytes(&line);
                    min_indent = min_indent.min(indent);
                    all_commented &= line[indent..].starts_with(prefix);
                }
                if !has_non_empty {
                    (min_indent, all_commented) = (0, false);
                }
                self.edit_selected_lines(first, last, |_, line| {
                    if has_non_empty && line.trim().is_empty() {
                        return None;
                    }
                    if all_commented {
                        let indent = leading_ws_bytes(line);
                        let sp =
                            usize::from(line.as_bytes().get(indent + prefix.len()) == Some(&b' '));
                        Some((indent, prefix.len() + sp, Cow::Borrowed("")))
                    } else {
                        Some((
                            min_indent.min(line.len()),
                            0,
                            Cow::Owned(format!("{prefix} ")),
                        ))
                    }
                })
            }
            CommentSyntax::Block(open, close) => {
                let (start, end) = (
                    self.buffer.line_start_byte(first),
                    self.buffer.line_byte_range(last).end,
                );
                let text = self.buffer.slice_to_string(start..end);
                let leading = &text[..leading_ws_bytes(&text)];
                let trimmed = text.trim();
                let replacement = if let Some(inner) = trimmed
                    .strip_prefix(open)
                    .and_then(|s| s.strip_suffix(close))
                {
                    format!(
                        "{leading}{}",
                        inner
                            .strip_prefix(' ')
                            .unwrap_or(inner)
                            .strip_suffix(' ')
                            .unwrap_or(inner)
                    )
                } else {
                    format!(
                        "{leading}{open} {} {close}",
                        text[leading.len()..].trim_end()
                    )
                };
                let caret = start + replacement.len();
                vec![self.record_single_edit(
                    start..end,
                    &replacement,
                    Selection::caret(caret),
                    EditKind::Other,
                    true,
                )]
            }
        }
    }

    pub(super) fn move_lines(&mut self, down: bool) -> Option<EditDelta> {
        let (first, last) = self.selected_line_bounds();
        if (!down && first == 0) || (down && last + 1 >= self.buffer.line_count()) {
            return None;
        }
        let (sf, sl) = if down {
            (first, last + 1)
        } else {
            (first - 1, last)
        };
        let (span_start, span_end) = (
            self.buffer.line_start_byte(sf),
            self.buffer.line_byte_range(sl).end,
        );
        let neighbor = self.buffer.line(if down { last + 1 } else { first - 1 });
        let shift = (neighbor.len() + 1) as isize * if down { 1 } else { -1 };
        let mut rebuilt = String::with_capacity(span_end - span_start);
        if down {
            rebuilt.push_str(&neighbor);
            for i in first..=last {
                rebuilt.push('\n');
                rebuilt.push_str(&self.buffer.line(i));
            }
        } else {
            for i in first..=last {
                if i > first {
                    rebuilt.push('\n');
                }
                rebuilt.push_str(&self.buffer.line(i));
            }
            rebuilt.push('\n');
            rebuilt.push_str(&neighbor);
        }
        drop(neighbor);
        let after = Selection {
            anchor: (self.selection.anchor as isize + shift).max(0) as usize,
            head: (self.selection.head as isize + shift).max(0) as usize,
        };
        Some(self.record_single_edit(span_start..span_end, &rebuilt, after, EditKind::Other, true))
    }

    pub(super) fn duplicate_selection_or_lines(&mut self) -> EditDelta {
        if !self.selection.is_empty() {
            let r = self.selection.range();
            let text = self.buffer.slice_to_string(r.clone());
            let after = Selection {
                anchor: r.end,
                head: r.end + text.len(),
            };
            return self.record_single_edit(r.end..r.end, &text, after, EditKind::Other, true);
        }
        let (first, last) = self.selected_line_bounds();
        let (start, end) = (
            self.buffer.line_start_byte(first),
            self.buffer.line_byte_range(last).end,
        );
        let inserted = format!("\n{}", self.buffer.slice_to_string(start..end));
        let shift = inserted.len();
        let after = Selection {
            anchor: self.selection.anchor + shift,
            head: self.selection.head + shift,
        };
        self.record_single_edit(end..end, &inserted, after, EditKind::Other, true)
    }

    fn apply_history(&mut self, redo: bool) -> Vec<EditDelta> {
        let Some(entry) = (if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        }) else {
            return Vec::new();
        };
        let mut deltas = Vec::with_capacity(entry.changes.len());
        if redo {
            for c in &entry.changes {
                deltas.push(self.buffer.replace_normalized(
                    c.start,
                    c.start + c.old_text.len(),
                    &c.new_text,
                ));
            }
            (self.selection, self.current_revision) = (
                self.clamp_selection(entry.after_selection),
                entry.revision_after,
            );
            self.undo.push(entry);
        } else {
            for c in entry.changes.iter().rev() {
                deltas.push(self.buffer.replace_normalized(
                    c.start,
                    c.start + c.new_text.len(),
                    &c.old_text,
                ));
            }
            (self.selection, self.current_revision) = (
                self.clamp_selection(entry.before_selection),
                entry.revision_before,
            );
            self.redo.push(entry);
        }
        self.goal_column = None;
        deltas
    }

    pub(super) fn undo(&mut self) -> Vec<EditDelta> {
        self.apply_history(false)
    }
    pub(super) fn redo(&mut self) -> Vec<EditDelta> {
        self.apply_history(true)
    }

    fn move_horizontal(&mut self, right: bool, extend: bool, word: bool) {
        self.goal_column = None;
        if !extend && !self.selection.is_empty() && !word {
            self.selection = Selection::caret(if right {
                self.selection.end()
            } else {
                self.selection.start()
            });
            return;
        }
        let target = match (right, word) {
            (false, true) => self.buffer.prev_word_byte(self.selection.head),
            (false, false) => self.buffer.prev_char_byte(self.selection.head),
            (true, true) => self.buffer.next_word_byte(self.selection.head),
            (true, false) => self.buffer.next_char_byte(self.selection.head),
        };
        self.move_head_to(target, extend);
    }

    pub(super) fn move_left(&mut self, extend: bool, word: bool) {
        self.move_horizontal(false, extend, word);
    }
    pub(super) fn move_right(&mut self, extend: bool, word: bool) {
        self.move_horizontal(true, extend, word);
    }

    pub(super) fn move_vertical(&mut self, line_delta: isize, extend: bool) {
        let (line_idx, col_byte) = self.buffer.byte_to_line_col(self.selection.head);
        let goal = self.goal_column.unwrap_or_else(|| {
            visual_column(&self.buffer.line(line_idx), col_byte, self.indent.width)
        });
        let target_line = (line_idx as isize + line_delta)
            .clamp(0, self.buffer.line_count().saturating_sub(1) as isize)
            as usize;
        if target_line == line_idx {
            self.move_head_to(
                if line_delta < 0 {
                    0
                } else {
                    self.buffer.len_bytes()
                },
                extend,
            );
            self.goal_column = None;
            return;
        }
        let col = byte_for_visual_column(&self.buffer.line(target_line), goal, self.indent.width);
        self.move_head_to(self.buffer.line_start_byte(target_line) + col, extend);
        self.goal_column = Some(goal);
    }

    pub(super) fn move_home(&mut self, extend: bool, document: bool) {
        self.goal_column = None;
        if document {
            self.move_head_to(0, extend);
            return;
        }
        let (li, col) = self.buffer.byte_to_line_col(self.selection.head);
        let line = self.buffer.line(li);
        let first_non_ws = leading_ws_bytes(&line);
        let target = if col == first_non_ws || first_non_ws == line.len() {
            0
        } else {
            first_non_ws
        };
        drop(line);
        self.move_head_to(self.buffer.line_start_byte(li) + target, extend);
    }

    pub(super) fn move_end(&mut self, extend: bool, document: bool) {
        self.goal_column = None;
        let target = if document {
            self.buffer.len_bytes()
        } else {
            self.buffer
                .line_byte_range(self.buffer.byte_to_line_col(self.selection.head).0)
                .end
        };
        self.move_head_to(target, extend);
    }

    pub(super) fn move_head_to(&mut self, byte: usize, extend: bool) {
        let b = self.buffer.clamp_byte(byte);
        if extend {
            self.selection.head = b;
        } else {
            self.selection = Selection::caret(b);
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

    pub(super) fn replace_all_matches(
        &mut self,
        matches: &[Range<usize>],
        replacement: &str,
    ) -> Vec<EditDelta> {
        if matches.is_empty() {
            return Vec::new();
        }
        let norm = normalize_crlf(replacement);
        let edits = matches
            .iter()
            .rev()
            .map(|m| (m.clone(), norm.as_ref().to_owned()))
            .collect();
        self.apply_batch_edits(edits, Selection::caret(matches[0].start + norm.len()))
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
        assert_eq!((buffer.line_count(), buffer.len_bytes()), (700, text.len()));
        let mut expected = 0usize;
        for i in 0..700 {
            assert_eq!(
                (
                    buffer.line_start_byte(i),
                    buffer.byte_to_line_col(expected),
                    buffer.byte_to_line_col(expected + 5)
                ),
                (expected, (i, 0), (i, 5))
            );
            expected += buffer.line(i).len() + 1;
        }
        let s300 = buffer.line_start_byte(300);
        buffer.replace_range(s300..s300 + 4, "UPDATED");
        assert_eq!(buffer.line(300), "UPDATED-300-😀");
        assert_eq!(
            buffer.line_start_byte(301),
            s300 + buffer.line(300).len() + 1
        );
        assert_eq!(buffer.len_bytes(), buffer.to_string_lossy_joined().len());
    }

    fn type_at_caret(doc: &mut EditorDoc, text: &str) {
        if doc.type_delimiter(text).is_none() {
            doc.insert_text(text, false);
        }
    }

    #[test]
    fn automatic_delimiters_nest_overtype_and_follow_utf8_edits() {
        let mut doc = EditorDoc::new("π", None);
        doc.selection = Selection::caret("π".len());
        for key in ["(", "[", "é", "]", ")"] {
            type_at_caret(&mut doc, key);
        }
        assert_eq!(doc.buffer.to_string_lossy_joined(), "π([é])");
        assert_eq!(doc.selection, Selection::caret("π([é])".len()));
        type_at_caret(&mut doc, "{");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "π([é]){}");
        doc.backspace();
        assert_eq!(doc.buffer.to_string_lossy_joined(), "π([é])");
        doc.undo();
        assert_eq!(doc.buffer.to_string_lossy_joined(), "π([é]){}");
    }

    #[test]
    fn surround_preserves_reversed_selection_and_is_one_undo_group() {
        let mut doc = EditorDoc::new("αβ\nxyz", Some("cpp"));
        let original = Selection {
            anchor: "αβ\nxy".len(),
            head: "α".len(),
        };
        doc.selection = original;
        type_at_caret(&mut doc, "[");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "α[β\nxy]z");
        assert_eq!(
            doc.selection,
            Selection {
                anchor: original.anchor + 1,
                head: original.head + 1
            }
        );
        doc.undo();
        assert_eq!(doc.buffer.to_string_lossy_joined(), "αβ\nxyz");
        assert_eq!(doc.selection, original);
        assert!(!doc.is_dirty());
        doc.redo();
        assert_eq!(doc.buffer.to_string_lossy_joined(), "α[β\nxy]z");
    }

    #[test]
    fn quotes_preserve_apostrophes_escapes_and_manual_closers() {
        let mut doc = EditorDoc::new("don", None);
        doc.selection = Selection::caret(3);
        type_at_caret(&mut doc, "'");
        type_at_caret(&mut doc, "t");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "don't");

        let mut doc = EditorDoc::new("say \"hello ", None);
        doc.selection = Selection::caret("say \"hello ".len());
        type_at_caret(&mut doc, "\"");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "say \"hello \"");

        let mut doc = EditorDoc::new("", None);
        for key in ["\"", "\\", "\"", "λ", "\""] {
            type_at_caret(&mut doc, key);
        }
        assert_eq!(doc.buffer.to_string_lossy_joined(), "\"\\\"λ\"");

        let mut doc = EditorDoc::new("()", None);
        doc.selection = Selection::caret(1);
        type_at_caret(&mut doc, ")");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "())");
        let mut doc = EditorDoc::new("()", None);
        doc.selection = Selection::caret(1);
        doc.backspace();
        assert_eq!(doc.buffer.to_string_lossy_joined(), ")");
        let mut doc = EditorDoc::new("", None);
        doc.insert_text("(", true);
        assert_eq!(doc.buffer.to_string_lossy_joined(), "(");
    }

    #[test]
    fn backticks_triple_quotes_lifetimes_and_word_apostrophes_behave_cleanly() {
        // Backticks pair, overtype, and delete cleanly.
        let mut doc = EditorDoc::new("", None);
        for key in ["`", "code", "`"] {
            type_at_caret(&mut doc, key);
        }
        assert_eq!(doc.buffer.to_string_lossy_joined(), "`code`");
        assert_eq!(doc.selection, Selection::caret("`code`".len()));

        // Typing triple quotes or triple backticks does not insert a 4th quote.
        for q in ["\"", "'", "`"] {
            let mut doc = EditorDoc::new("", None);
            for _ in 0..3 {
                type_at_caret(&mut doc, q);
            }
            assert_eq!(doc.buffer.to_string_lossy_joined(), q.repeat(3));
        }

        // Rust lifetimes do not auto-pair or block later double-quote pairs on the same line.
        let mut doc = EditorDoc::new("fn f(x: &", Some("rust"));
        doc.selection = Selection::caret(doc.buffer.len_bytes());
        for key in ["'", "a", " ", "str", ")", " ", "{", " ", "\""] {
            type_at_caret(&mut doc, key);
        }
        assert_eq!(
            doc.buffer.to_string_lossy_joined(),
            "fn f(x: &'a str) { \"\"}"
        );

        // Plural/word-final apostrophes do not disable later double-quote pairs.
        let mut doc = EditorDoc::new("// The users' ", Some("rust"));
        doc.selection = Selection::caret(doc.buffer.len_bytes());
        type_at_caret(&mut doc, "\"");
        assert_eq!(doc.buffer.to_string_lossy_joined(), "// The users' \"\"");
    }

    #[test]
    fn undo_redo_tracks_clean_revision_and_coalescing() {
        let mut doc = EditorDoc::new("hello", Some("rust"));
        assert!(!doc.is_dirty());
        doc.move_end(false, false);
        doc.insert_text("!", false);
        assert!(doc.is_dirty() && doc.buffer.to_string_lossy_joined() == "hello!");
        doc.undo();
        assert!(!doc.is_dirty() && doc.buffer.to_string_lossy_joined() == "hello");
        doc.redo();
        assert!(doc.is_dirty() && doc.buffer.to_string_lossy_joined() == "hello!");
        let saved_rev = doc.revision();
        doc.insert_text(" world", true);
        doc.mark_saved(saved_rev);
        assert!(doc.is_dirty());
        doc.undo();
        assert!(!doc.is_dirty() && doc.buffer.to_string_lossy_joined() == "hello!");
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
                character: 4
            }
        );
    }

    #[test]
    fn search_supports_case_sensitivity_whole_word_and_replace_all() {
        let mut doc = EditorDoc::new("foo Foo foobar\nfoo", None);
        assert_eq!(find_matches(&doc.buffer, "foo", false, false).len(), 4);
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
        let (byte_b, byte_c) = ("a😀".len(), "a😀b\n".len());
        assert_eq!(
            (buffer.byte_to_utf16(byte_b), buffer.utf16_to_byte(3)),
            (3, byte_b)
        );
        assert_eq!(buffer.utf16_to_byte(buffer.byte_to_utf16(byte_c)), byte_c);
    }
}
