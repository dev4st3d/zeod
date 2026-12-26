//! Pure link detection for visible terminal rows (OSC 8 hyperlinks, URLs, and project paths).
//!
//! Hover probing stays strictly in memory; filesystem confinement checks run
//! on a background worker only for candidate file links.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use super::terminal_engine::{RowLinkContext, TerminalEngine};

const MAX_LINK_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileCandidate {
    pub(crate) path: String,
    pub(crate) line: Option<u32>,
    pub(crate) column: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    Url(String),
    File(FileCandidate),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalLink {
    pub(crate) row: usize,
    pub(crate) cols: Range<usize>,
    pub(crate) target: LinkTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedLink {
    Url(String),
    File {
        path: PathBuf,
        line: Option<u32>,
        column: Option<u32>,
    },
}

/// Detect an OSC 8 hyperlink, HTTP(S) URL, or project file path candidate at `(row, col)`.
pub(crate) fn link_at(engine: &TerminalEngine, row: usize, col: usize) -> Option<TerminalLink> {
    match engine.link_context_at(row, col)? {
        RowLinkContext::Hyperlink { cols, uri } => Some(TerminalLink {
            row,
            cols,
            target: parse_osc8_uri(&uri)?,
        }),
        RowLinkContext::Token {
            text,
            byte_cols,
            anchor,
        } => {
            if text.len() > MAX_LINK_BYTES {
                return None;
            }
            if let Some((s, e, url)) = extract_url(&text) {
                let cols = byte_range_to_cols(&byte_cols, s..e)?;
                if cols.contains(&anchor) {
                    return Some(TerminalLink {
                        row,
                        cols,
                        target: LinkTarget::Url(url),
                    });
                }
            }
            let (s, e, candidate) = extract_file_candidate(&text)?;
            let cols = byte_range_to_cols(&byte_cols, s..e)?;
            cols.contains(&anchor).then_some(TerminalLink {
                row,
                cols,
                target: LinkTarget::File(candidate),
            })
        }
    }
}

#[cfg(test)]
pub(crate) fn resolve_project_file(project: &Path, candidate: &FileCandidate) -> Option<PathBuf> {
    resolve_project_file_in_root(&fs::canonicalize(project).ok()?, candidate)
}

/// Resolve a file candidate using an already-canonicalized project root.
pub(crate) fn resolve_project_file_in_root(
    root: &Path,
    candidate: &FileCandidate,
) -> Option<PathBuf> {
    let raw = candidate.path.trim();
    if raw.is_empty() {
        return None;
    }
    let check = |probe: PathBuf| -> Option<PathBuf> {
        let canonical = fs::canonicalize(probe).ok()?;
        (canonical.starts_with(root) && canonical.is_file())
            .then(|| super::paths::without_windows_verbatim_prefix(&canonical))
    };
    let direct = Path::new(raw);
    if direct.is_absolute() {
        return check(direct.to_path_buf());
    }
    if let Some(found) = check(root.join(direct)) {
        return Some(found);
    }
    let stripped = ["a/", "b/", r"a\", r"b\"]
        .into_iter()
        .find_map(|p| raw.strip_prefix(p))?;
    check(root.join(stripped))
}

fn parse_osc8_uri(uri: &str) -> Option<LinkTarget> {
    let uri = uri.trim();
    if uri.is_empty() || uri.len() > MAX_LINK_BYTES || uri.chars().any(char::is_control) {
        return None;
    }
    if strip_ci(uri, "https://").is_some() || strip_ci(uri, "http://").is_some() {
        return Some(LinkTarget::Url(uri.to_owned()));
    }
    let rest = strip_ci(uri, "file://")?;
    let path_part = rest.split(['#', '?']).next().unwrap_or(rest);
    let without_host = strip_ci(path_part, "localhost").unwrap_or(path_part);
    if !without_host.starts_with('/') {
        return None;
    }
    let decoded = percent_decode(without_host)?;
    let path = if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        decoded[1..].to_owned()
    } else {
        decoded
    };
    (!path.is_empty()).then_some(LinkTarget::File(FileCandidate {
        path,
        line: None,
        column: None,
    }))
}

fn strip_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    (value.len() >= prefix.len() && value[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &value[prefix.len()..])
}

fn percent_decode(input: &str) -> Option<String> {
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn byte_range_to_cols(byte_cols: &[(u16, u16)], bytes: Range<usize>) -> Option<Range<usize>> {
    (!bytes.is_empty() && bytes.end <= byte_cols.len())
        .then(|| usize::from(byte_cols[bytes.start].0)..usize::from(byte_cols[bytes.end - 1].1))
}

fn extract_url(token: &str) -> Option<(usize, usize, String)> {
    let start = match (token.find("https://"), token.find("http://")) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return None,
    };
    let mut end = token[start..]
        .find(['"', '\'', '`', '<', '>'])
        .map_or(token.len(), |s| start + s);
    let (mut paren, mut bracket, mut brace) = (0i32, 0i32, 0i32);
    for ch in token[start..end].chars() {
        match ch {
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            '{' => brace += 1,
            '}' => brace -= 1,
            _ => {}
        }
    }
    while let Some(last) = token[start..end].chars().next_back() {
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' if paren < 0 => {
                paren += 1;
                true
            }
            ']' if bracket < 0 => {
                bracket += 1;
                true
            }
            '}' if brace < 0 => {
                brace += 1;
                true
            }
            _ => false,
        };
        if trim {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    let url = &token[start..end];
    let after = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = after.split(['/', '?', '#']).next().unwrap_or("");
    (!host.is_empty() && !host.starts_with('.')).then(|| (start, end, url.to_owned()))
}

fn extract_file_candidate(token: &str) -> Option<(usize, usize, FileCandidate)> {
    let start = token.len()
        - token
            .trim_start_matches(['"', '\'', '`', '(', '[', '<', '{'])
            .len();
    let mut end = token.len();
    let mut paren_loc = None;
    while end > start {
        let slice = &token[start..end];
        let last = slice.chars().next_back()?;
        if last == ')' {
            if let Some(parsed) = parse_paren_location(slice) {
                paren_loc = Some(parsed);
                break;
            }
            end -= 1;
        } else if matches!(
            last,
            '"' | '\'' | '`' | ']' | '>' | '}' | ',' | ';' | ':' | '.'
        ) {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    let slice = &token[start..end];
    if slice.is_empty() || slice.contains("://") {
        return None;
    }
    let (path, line, column) = match paren_loc {
        Some((p, l, c)) => (p, Some(l), c),
        None => parse_colon_location(slice),
    };
    looks_like_file_path(path).then(|| {
        (
            start,
            end,
            FileCandidate {
                path: path.to_owned(),
                line,
                column,
            },
        )
    })
}

fn parse_paren_location(slice: &str) -> Option<(&str, u32, Option<u32>)> {
    let inner = slice.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let path = &inner[..open];
    if path.is_empty() {
        return None;
    }
    let coords = &inner[open + 1..];
    match coords.split_once(',') {
        Some((l, c)) => Some((
            path,
            parse_pos_u32(l.trim())?,
            Some(parse_pos_u32(c.trim())?),
        )),
        None => Some((path, parse_pos_u32(coords.trim())?, None)),
    }
}

fn parse_colon_location(slice: &str) -> (&str, Option<u32>, Option<u32>) {
    let drive = usize::from(
        slice.len() >= 2
            && slice.as_bytes()[0].is_ascii_alphabetic()
            && slice.as_bytes()[1] == b':',
    ) * 2;
    let mut parts = slice[drive..].rsplitn(3, ':');
    let (first, second, third) = (parts.next().unwrap_or(""), parts.next(), parts.next());
    if let (Some(mid), Some(rest)) = (second, third)
        && let (Some(line), Some(col)) = (parse_pos_u32(mid), parse_pos_u32(first))
    {
        return (&slice[..drive + rest.len()], Some(line), Some(col));
    }
    if let Some(rest) = second
        && let Some(line) = parse_pos_u32(first)
    {
        return (&slice[..drive + rest.len()], Some(line), None);
    }
    (slice, None, None)
}

fn parse_pos_u32(v: &str) -> Option<u32> {
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .then(|| v.parse::<u32>().ok().filter(|&n| n > 0))
        .flatten()
}

fn looks_like_file_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 512
        || matches!(path, "." | "..")
        || path.ends_with(['/', '\\'])
        || path
            .chars()
            .any(|c| c.is_control() || matches!(c, '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return false;
    }
    if path.contains(['/', '\\']) {
        return true;
    }
    let Some((stem, ext)) = path.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 16
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;

    fn engine_from(output: &[u8]) -> TerminalEngine {
        let mut engine = TerminalEngine::new(2, 120);
        engine.feed(output);
        engine
    }

    #[test]
    fn detects_plain_urls_and_strips_surrounding_punctuation() {
        let e = engine_from(b"See (https://example.com/a_(b)), now.");
        let found = link_at(&e, 0, 10).unwrap();
        assert_eq!(
            (found.target, found.cols),
            (LinkTarget::Url("https://example.com/a_(b)".into()), 5..30)
        );
        assert!(link_at(&e, 0, 0).is_none() && link_at(&e, 0, 31).is_none());
    }

    #[test]
    fn detects_osc8_hyperlinks_and_blocks_unsafe_schemes() {
        let e = engine_from(b"click \x1b]8;;https://zed.dev\x07here\x1b]8;;\x07!");
        let found = link_at(&e, 0, 7).unwrap();
        assert_eq!(
            (found.target, found.cols),
            (LinkTarget::Url("https://zed.dev".into()), 6..10)
        );
        assert!(
            link_at(
                &engine_from(b"\x1b]8;;javascript:alert(1)\x07bad\x1b]8;;\x07"),
                0,
                1
            )
            .is_none()
        );
    }

    #[test]
    fn detects_rust_windows_and_msvc_file_locations() {
        let found = link_at(&engine_from(b"  --> src/views/terminal.rs:412:15"), 0, 12).unwrap();
        assert_eq!(
            found.target,
            LinkTarget::File(FileCandidate {
                path: "src/views/terminal.rs".into(),
                line: Some(412),
                column: Some(15)
            })
        );
        let found = link_at(&engine_from(b"src\\app.rs(24,8): warning"), 0, 4).unwrap();
        assert_eq!(
            found.target,
            LinkTarget::File(FileCandidate {
                path: r"src\app.rs".into(),
                line: Some(24),
                column: Some(8)
            })
        );
    }

    #[test]
    fn resolves_project_files_and_rejects_paths_outside_project() {
        let root = TestDir::new("terminal-links");
        let file = root.0.join("src/main.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "fn main() {}\n").unwrap();
        let outside = TestDir::new("terminal-links-outside");
        let escaped = outside.0.join("secret.txt");
        fs::write(&escaped, "nope").unwrap();

        let expected = Some(crate::services::paths::without_windows_verbatim_prefix(
            &file,
        ));
        let cand = |p: &str, l: Option<u32>| FileCandidate {
            path: p.into(),
            line: l,
            column: None,
        };
        assert_eq!(
            resolve_project_file(&root.0, &cand("src/main.rs", Some(1))),
            expected
        );
        assert_eq!(
            resolve_project_file(&root.0, &cand("b/src/main.rs", None)),
            expected
        );
        assert_eq!(
            resolve_project_file(&root.0, &cand(&escaped.to_string_lossy(), None)),
            None
        );
        assert_eq!(
            resolve_project_file(&root.0, &cand("src/does_not_exist.rs", None)),
            None
        );
    }
}
