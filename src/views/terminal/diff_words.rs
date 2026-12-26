//! Word-level changes inside a replaced line pair: text in, byte ranges out.

use std::ops::Range;

const MIN_SIMILARITY: f32 = 0.4;
const MAX_CELLS: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct WordChanges {
    pub(super) before: Vec<Range<usize>>,
    pub(super) after: Vec<Range<usize>>,
}

#[derive(Default)]
pub(super) struct WordDiffScratch {
    old_kept: Vec<bool>,
    new_kept: Vec<bool>,
    table: Vec<u16>,
}

fn token_class(ch: char) -> u8 {
    if ch.is_alphanumeric() || ch == '_' {
        0
    } else if ch.is_whitespace() {
        1
    } else {
        2
    }
}

fn tokens(text: &str) -> Vec<(&str, Range<usize>)> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, first)) = chars.next() {
        let kind = token_class(first);
        let mut end = start + first.len_utf8();
        if kind != 2 {
            while let Some(&(next, ch)) = chars.peek() {
                if token_class(ch) != kind {
                    break;
                }
                end = next + ch.len_utf8();
                chars.next();
            }
        }
        out.push((&text[start..end], start..end));
    }
    out
}

impl WordDiffScratch {
    pub(super) fn changes(&mut self, before: &str, after: &str) -> Option<WordChanges> {
        if before == after {
            return None;
        }
        let (old, new) = (tokens(before), tokens(after));
        let shortest = old.len().min(new.len());
        let prefix = (0..shortest).take_while(|&i| old[i].0 == new[i].0).count();
        let suffix = (0..shortest - prefix)
            .take_while(|&k| old[old.len() - 1 - k].0 == new[new.len() - 1 - k].0)
            .count();

        for (kept, len) in [
            (&mut self.old_kept, old.len()),
            (&mut self.new_kept, new.len()),
        ] {
            kept.clear();
            kept.resize(len, false);
            kept[..prefix].fill(true);
            kept[len - suffix..].fill(true);
        }

        let (rows, cols) = (old.len() - suffix - prefix, new.len() - suffix - prefix);
        if rows > 0 && cols > 0 && rows * cols <= MAX_CELLS {
            let width = cols + 1;
            self.table.clear();
            self.table.resize((rows + 1) * width, 0);
            for i in (0..rows).rev() {
                let ot = old[prefix + i].0;
                for j in (0..cols).rev() {
                    self.table[i * width + j] = if ot == new[prefix + j].0 {
                        self.table[(i + 1) * width + j + 1] + 1
                    } else {
                        self.table[(i + 1) * width + j].max(self.table[i * width + j + 1])
                    };
                }
            }
            let (mut i, mut j) = (0, 0);
            while i < rows && j < cols {
                if old[prefix + i].0 == new[prefix + j].0 {
                    self.old_kept[prefix + i] = true;
                    self.new_kept[prefix + j] = true;
                    i += 1;
                    j += 1;
                } else if self.table[(i + 1) * width + j] >= self.table[i * width + j + 1] {
                    i += 1;
                } else {
                    j += 1;
                }
            }
        }

        let count_words = |toks: &[(&str, Range<usize>)], kept: &[bool]| {
            toks.iter()
                .zip(kept)
                .filter(|((t, _), _)| !t.trim().is_empty())
                .fold((0usize, 0usize), |(all, shared), (_, &k)| {
                    (all + 1, shared + usize::from(k))
                })
        };
        let ((old_words, shared), (new_words, _)) = (
            count_words(&old, &self.old_kept),
            count_words(&new, &self.new_kept),
        );
        if old_words + new_words == 0
            || ((2 * shared) as f32 / (old_words + new_words) as f32) < MIN_SIMILARITY
        {
            return None;
        }
        let result = WordChanges {
            before: changed_ranges(&old, &mut self.old_kept),
            after: changed_ranges(&new, &mut self.new_kept),
        };
        (!result.before.is_empty() || !result.after.is_empty()).then_some(result)
    }
}

fn changed_ranges(tokens: &[(&str, Range<usize>)], kept: &mut [bool]) -> Vec<Range<usize>> {
    for i in 1..tokens.len().saturating_sub(1) {
        if kept[i] && !kept[i - 1] && !kept[i + 1] && tokens[i].0.trim().is_empty() {
            kept[i] = false;
        }
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for ((_, range), &k) in tokens.iter().zip(kept.iter()) {
        if !k {
            match ranges.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => ranges.push(range.clone()),
            }
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(before: &str, after: &str) -> Option<WordChanges> {
        WordDiffScratch::default().changes(before, after)
    }
    fn pieces<'a>(text: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
        ranges.iter().map(|r| &text[r.clone()]).collect()
    }

    #[test]
    fn a_replaced_word_is_the_only_emphasis() {
        let (old, new) = ("let total = count(1);", "let total = count(2);");
        let c = changes(old, new).unwrap();
        assert_eq!(
            (pieces(old, &c.before), pieces(new, &c.after)),
            (vec!["1"], vec!["2"])
        );
    }

    #[test]
    fn separated_edits_are_aligned_instead_of_spanning_the_line() {
        let (old, new) = ("alpha + keep + beta", "gamma + keep + delta");
        let c = changes(old, new).unwrap();
        assert_eq!(pieces(old, &c.before), ["alpha", "beta"]);
        assert_eq!(pieces(new, &c.after), ["gamma", "delta"]);
    }

    #[test]
    fn additions_only_mark_the_new_side() {
        let c = changes("call(a)", "call(a, b)").unwrap();
        assert!(c.before.is_empty());
        assert_eq!(pieces("call(a, b)", &c.after), [", b"]);
    }

    #[test]
    fn whitespace_between_two_edits_joins_them() {
        let (old, new) = ("let foo bar = 1;", "let baz qux = 1;");
        let c = changes(old, new).unwrap();
        assert_eq!(
            (pieces(old, &c.before), pieces(new, &c.after)),
            (vec!["foo bar"], vec!["baz qux"])
        );
    }

    #[test]
    fn indentation_changes_are_visible() {
        let c = changes("    return x;", "  return x;").unwrap();
        assert_eq!(c.before.len(), 1);
        assert_eq!(c.after.len(), 1);
        assert_eq!((&c.before[0], &c.after[0]), (&(0..4), &(0..2)));
    }

    #[test]
    fn ranges_stay_on_character_boundaries_for_unicode() {
        let (old, new) = ("café → 界 x", "café → 界 y");
        let c = changes(old, new).unwrap();
        assert_eq!(
            (pieces(old, &c.before), pieces(new, &c.after)),
            (vec!["x"], vec!["y"])
        );
    }

    #[test]
    fn identical_and_rewritten_lines_get_no_word_emphasis() {
        assert_eq!(changes("same line", "same line"), None);
        assert_eq!(
            changes("fn parse(input: &str)", "struct Cache { entries: Vec<u8> }"),
            None
        );
        assert_eq!(changes("   ", "\t"), None);
    }

    #[test]
    fn long_lines_skip_alignment_but_keep_edits_near_a_shared_head() {
        let line = |a: &str, b: &str| {
            let mid = (0..150)
                .map(|i| format!("w{i}"))
                .collect::<Vec<_>>()
                .join(" ");
            format!("{a} {mid} {b}")
        };
        assert_eq!(changes(&line("one", "two"), &line("uno", "dos")), None);
        let (old, new) = (line("one", "two"), line("one", "dos"));
        let c = changes(&old, &new).unwrap();
        assert_eq!(
            (pieces(&old, &c.before), pieces(&new, &c.after)),
            (vec!["two"], vec!["dos"])
        );
    }
}
