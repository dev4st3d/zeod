//! Bounded Git inspection and explicit, non-forced local branch switching.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_STATUS_ENTRIES: usize = 2_000;
pub(crate) const FULL_CONTEXT: &str = "--unified=1000000";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const DIFF_FORMAT_ARGS: &[&str] = &[
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--output-indicator-new=+",
    "--output-indicator-old=-",
    "--output-indicator-context= ",
    FULL_CONTEXT,
];

pub(crate) mod workflow;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitEntry {
    pub(crate) path: PathBuf,
    pub(crate) relative_path: PathBuf,
    pub(crate) original_path: Option<PathBuf>,
    pub(crate) index_status: char,
    pub(crate) worktree_status: char,
    pub(crate) untracked: bool,
    pub(crate) conflicted: bool,
    pub(crate) line_stats: Option<GitLineStats>,
    pub(crate) staged_stats: Option<GitLineStats>,
    pub(crate) working_stats: Option<GitLineStats>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GitLineStats {
    pub(crate) additions: usize,
    pub(crate) deletions: usize,
}

impl GitEntry {
    pub(crate) fn stats(&self, kind: DiffKind) -> Option<GitLineStats> {
        match kind {
            DiffKind::Staged => self.staged_stats,
            DiffKind::WorkingTree => self.working_stats,
        }
    }

    pub(crate) fn marker(&self, kind: DiffKind) -> &'static str {
        if self.conflicted {
            return "!";
        }
        if self.untracked {
            return "U";
        }
        match if kind == DiffKind::Staged {
            self.index_status
        } else {
            self.worktree_status
        } {
            'A' => "A",
            'D' => "D",
            'R' => "R",
            'C' => "C",
            _ => "M",
        }
    }

    pub(crate) fn staged(&self) -> bool {
        !self.untracked && !matches!(self.index_status, ' ' | '!')
    }

    pub(crate) fn unstaged(&self) -> bool {
        self.untracked || !matches!(self.worktree_status, ' ' | '!')
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitStatus {
    pub(crate) branch: String,
    pub(crate) entries: Vec<GitEntry>,
    pub(crate) truncated: bool,
    /// Ignored, untracked paths; wholly ignored directories appear once.
    pub(crate) ignored: Vec<PathBuf>,
}

impl GitStatus {
    pub(crate) fn line_stats(&self) -> Option<GitLineStats> {
        if self.truncated {
            return None;
        }
        self.entries
            .iter()
            .try_fold(GitLineStats::default(), |total, entry| {
                let lines = entry.line_stats?;
                Some(GitLineStats {
                    additions: total.additions.checked_add(lines.additions)?,
                    deletions: total.deletions.checked_add(lines.deletions)?,
                })
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DiffKind {
    Staged,
    WorkingTree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewFile {
    pub(crate) path: PathBuf,
    pub(crate) kind: DiffKind,
    pub(crate) position: usize,
    pub(crate) total: usize,
    pub(crate) marker: &'static str,
    pub(crate) commit: Option<Arc<workflow::CommitDetails>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReviewAction {
    Navigate(i32),
    Stage,
    Discard,
    SelectFile(usize),
    SelectParent(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DiffContent {
    Loading,
    Ready(String),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitDiff {
    pub(crate) text: String,
    pub(crate) truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitError {
    Unavailable,
    NotRepository,
    ReadFailed,
    TimedOut,
    InvalidPath,
    InvalidOutput,
    SwitchFailed,
}

impl fmt::Display for GitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "Git is not available. Install Git and reopen the app.",
            Self::NotRepository => "This folder is not a Git repository.",
            Self::ReadFailed => "Git could not read this project. Check its permissions and refresh.",
            Self::TimedOut => "Git took too long to respond. Try refreshing this project.",
            Self::InvalidPath => "Choose a file inside this project to view its changes.",
            Self::InvalidOutput => "Git returned an unreadable status. Try refreshing this project.",
            Self::SwitchFailed => "Could not switch branches. Commit or stash conflicting changes and check whether the branch is open in another worktree.",
        })
    }
}

impl std::error::Error for GitError {}

pub(crate) fn branches(root: &Path) -> Result<Vec<String>, GitError> {
    let output = checked_output(run_git(
        root,
        &args(&["for-each-ref", "--format=%(refname:short)", "refs/heads/"]),
    )?)?;
    if output.truncated {
        return Err(GitError::InvalidOutput);
    }
    Ok(String::from_utf8(output.bytes)
        .map_err(|_| GitError::InvalidOutput)?
        .lines()
        .map(str::to_owned)
        .collect())
}

pub(crate) fn switch_branch(root: &Path, branch: &str) -> Result<(), GitError> {
    if !branches(root)?.iter().any(|name| name == branch) {
        return Err(GitError::InvalidPath);
    }
    // Explicit local branches only. No force, auto-stash, remote guessing or hooks.
    let output = run_git(
        root,
        &args(&[
            "-c",
            "core.hooksPath=/dev/null",
            "switch",
            "--no-guess",
            "--",
            branch,
        ]),
    )?;
    output.success.then_some(()).ok_or(GitError::SwitchFailed)
}

/// Create and switch to a new local branch at HEAD (including unborn repositories).
pub(crate) fn create_branch(root: &Path, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Write a branch name first.".into());
    }
    if name.starts_with('-')
        || name.chars().any(char::is_control)
        || !run_git(root, &args(&["check-ref-format", "--branch", name]))
            .map_err(|e| e.to_string())?
            .success
    {
        return Err("Choose a valid branch name.".into());
    }
    if branches(root)
        .map_err(|e| e.to_string())?
        .iter()
        .any(|b| b == name)
    {
        return Err("A branch with that name already exists.".into());
    }
    let output = run_git(
        root,
        &args(&["-c", "core.hooksPath=/dev/null", "checkout", "-b", name]),
    )
    .map_err(|e| e.to_string())?;
    output.success.then_some(()).ok_or_else(|| {
        "Could not create that branch. Check the name and repository state, then retry.".into()
    })
}

#[derive(Clone, Debug)]
pub(crate) struct ChangeRow {
    pub(crate) path: PathBuf,
    /// Display name: a file name, or a merged folder chain such as `views/terminal`.
    pub(crate) label: String,
    pub(crate) depth: usize,
    pub(crate) kind: DiffKind,
    pub(crate) entry: Option<usize>,
    pub(crate) count: usize,
}

pub(crate) fn change_rows(
    status: &GitStatus,
    collapsed: &HashSet<(DiffKind, PathBuf)>,
) -> Vec<ChangeRow> {
    filtered_change_rows(status, collapsed, "")
}

pub(crate) fn filtered_change_rows(
    status: &GitStatus,
    collapsed: &HashSet<(DiffKind, PathBuf)>,
    query: &str,
) -> Vec<ChangeRow> {
    let query = query.trim().to_lowercase().replace('\\', "/");
    #[derive(Default)]
    struct Node {
        count: usize,
        children: BTreeMap<OsString, Node>,
        entry: Option<usize>,
    }
    fn append(
        node: &Node,
        path: &Path,
        depth: usize,
        kind: DiffKind,
        collapsed: &HashSet<(DiffKind, PathBuf)>,
        rows: &mut Vec<ChangeRow>,
    ) {
        for directory in [true, false] {
            for (name, mut child) in &node.children {
                if child.entry.is_none() != directory {
                    continue;
                }
                let mut path = path.join(name);
                let mut label = name.to_string_lossy().into_owned();
                while directory && child.children.len() == 1 {
                    let Some((name, only)) = child
                        .children
                        .first_key_value()
                        .filter(|(_, o)| o.entry.is_none())
                    else {
                        break;
                    };
                    path.push(name);
                    label.push('/');
                    label.push_str(&name.to_string_lossy());
                    child = only;
                }
                let open = directory && !collapsed.contains(&(kind, path.clone()));
                rows.push(ChangeRow {
                    path: path.clone(),
                    label,
                    depth,
                    kind,
                    entry: child.entry,
                    count: child.count,
                });
                if open {
                    append(child, &path, depth + 1, kind, collapsed, rows);
                }
            }
        }
    }
    let mut rows = Vec::new();
    for kind in [DiffKind::Staged, DiffKind::WorkingTree] {
        let mut root = Node::default();
        for (index, entry) in status.entries.iter().enumerate() {
            if !(if kind == DiffKind::Staged {
                entry.staged()
            } else {
                entry.unstaged()
            }) {
                continue;
            }
            if !query.is_empty()
                && !entry
                    .relative_path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_lowercase()
                    .contains(&query)
            {
                continue;
            }
            root.count += 1;
            let mut node = &mut root;
            for component in entry.relative_path.components() {
                node = node
                    .children
                    .entry(component.as_os_str().to_owned())
                    .or_default();
                node.count += 1;
            }
            node.entry = Some(index);
        }
        if root.children.is_empty() {
            continue;
        }
        rows.push(ChangeRow {
            path: PathBuf::new(),
            label: String::new(),
            depth: 0,
            kind,
            entry: None,
            count: root.count,
        });
        if !collapsed.contains(&(kind, PathBuf::new())) {
            append(&root, Path::new(""), 1, kind, collapsed, &mut rows);
        }
    }
    rows
}

struct CommandOutput {
    bytes: Vec<u8>,
    stderr: Vec<u8>,
    success: bool,
    truncated: bool,
}

fn read_pipe(mut pipe: impl Read, limit: usize, exceeded: &AtomicBool) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8 * 1024];
    loop {
        let count = pipe.read(&mut chunk)?;
        if count == 0 {
            return Ok(bytes);
        }
        let available = limit.saturating_sub(bytes.len());
        bytes.extend_from_slice(&chunk[..count.min(available)]);
        if count > available {
            exceeded.store(true, Ordering::Release);
            return Ok(bytes);
        }
    }
}

fn run_git(root: &Path, args: &[OsString]) -> Result<CommandOutput, GitError> {
    run_git_with_input(root, args, None, COMMAND_TIMEOUT)
}

struct ChildGuard(std::process::Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_git_with_input(
    root: &Path,
    args: &[OsString],
    input: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<CommandOutput, GitError> {
    let mut command = Command::new("git");
    command
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "color.ui=false",
        ])
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = ChildGuard(command.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            GitError::Unavailable
        } else {
            GitError::ReadFailed
        }
    })?);
    let stdout = child.0.stdout.take().ok_or(GitError::ReadFailed)?;
    let stderr = child.0.stderr.take().ok_or(GitError::ReadFailed)?;
    let input_writer = match input {
        Some(bytes) => {
            let mut stdin = child.0.stdin.take().ok_or(GitError::ReadFailed)?;
            Some(
                thread::Builder::new()
                    .name("zeod-git-input".into())
                    .spawn(move || stdin.write_all(&bytes))
                    .map_err(|_| GitError::ReadFailed)?,
            )
        }
        None => None,
    };
    let output_exceeded = Arc::new(AtomicBool::new(false));
    let error_exceeded = Arc::new(AtomicBool::new(false));
    fn spawn_reader<R: Read + Send + 'static>(
        name: &str,
        pipe: R,
        limit: usize,
        exceeded: &Arc<AtomicBool>,
    ) -> Result<thread::JoinHandle<io::Result<Vec<u8>>>, GitError> {
        let exceeded = Arc::clone(exceeded);
        thread::Builder::new()
            .name(name.into())
            .spawn(move || read_pipe(pipe, limit, &exceeded))
            .map_err(|_| GitError::ReadFailed)
    }
    let output_reader = spawn_reader(
        "zeod-git-output",
        stdout,
        MAX_OUTPUT_BYTES,
        &output_exceeded,
    )?;
    let error_reader = spawn_reader("zeod-git-error", stderr, 16 * 1024, &error_exceeded)?;
    let started = Instant::now();
    let mut poll_ms = 1u64;
    let completion = loop {
        match child.0.try_wait() {
            Ok(Some(status)) => break Ok(status.success()),
            Ok(None) => {}
            Err(_) => break Err(GitError::ReadFailed),
        }
        if error_exceeded.load(Ordering::Acquire) {
            break Err(GitError::ReadFailed);
        }
        if output_exceeded.load(Ordering::Acquire) {
            break Ok(false);
        }
        if started.elapsed() >= timeout {
            break Err(GitError::TimedOut);
        }
        thread::sleep(Duration::from_millis(poll_ms));
        poll_ms = (poll_ms * 2).min(10);
    };
    drop(child);
    let success = completion?;
    let mut drain_ms = 1u64;
    while !output_reader.is_finished()
        || !error_reader.is_finished()
        || input_writer.as_ref().is_some_and(|w| !w.is_finished())
    {
        if started.elapsed() >= timeout {
            return Err(GitError::TimedOut);
        }
        thread::sleep(Duration::from_millis(drain_ms));
        drain_ms = (drain_ms * 2).min(10);
    }
    let join_io = |h: thread::JoinHandle<io::Result<Vec<u8>>>| {
        h.join()
            .map_err(|_| GitError::ReadFailed)?
            .map_err(|_| GitError::ReadFailed)
    };
    let bytes = join_io(output_reader)?;
    let stderr = join_io(error_reader)?;
    if let Some(writer) = input_writer {
        let wrote = writer.join().map_err(|_| GitError::ReadFailed)?;
        if success {
            wrote.map_err(|_| GitError::ReadFailed)?;
        }
    }
    if error_exceeded.load(Ordering::Acquire) {
        return Err(GitError::ReadFailed);
    }
    Ok(CommandOutput {
        bytes,
        stderr,
        success,
        truncated: output_exceeded.load(Ordering::Acquire),
    })
}

fn literal(path: &Path) -> OsString {
    let mut value = OsString::from(":(literal)");
    value.push(path);
    value
}

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(|v| OsString::from(*v)).collect()
}

fn diff_base_args(prefix: &[&str]) -> Vec<OsString> {
    let mut arguments = Vec::with_capacity(2 + prefix.len() + DIFF_FORMAT_ARGS.len() + 4);
    arguments.extend(args(&["-c", "diff.suppressBlankEmpty=false"]));
    arguments.extend(args(prefix));
    arguments.extend(args(DIFF_FORMAT_ARGS));
    arguments
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn checked_output(output: CommandOutput) -> Result<CommandOutput, GitError> {
    if output.success || output.truncated {
        return Ok(output);
    }
    if String::from_utf8_lossy(&output.stderr).contains("not a git repository") {
        Err(GitError::NotRepository)
    } else {
        Err(GitError::ReadFailed)
    }
}

fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf, GitError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|_| GitError::InvalidOutput)
    }
}

fn relative_path(path: &Path) -> Result<(), GitError> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(GitError::InvalidPath);
    }
    Ok(())
}

struct StatusV2 {
    status: GitStatus,
    head: Option<String>,
    branch: Option<String>,
    ahead: Option<usize>,
    behind: Option<usize>,
}

fn parse_status_v2(
    root: &Path,
    bytes: &[u8],
    mut truncated: bool,
    include_ignored: bool,
) -> Result<StatusV2, GitError> {
    let mut records = bytes.split_inclusive(|b| *b == 0);
    let (mut branch_display, mut branch_opt) = (String::from("Detached HEAD"), None);
    let (mut head, mut ahead, mut behind) = (None, None, None);
    let (mut entries, mut ignored, mut entries_capped) = (Vec::new(), Vec::new(), false);

    while let Some(record) = records.next() {
        let Some(record) = record.strip_suffix(&[0]) else {
            if truncated {
                break;
            }
            return Err(GitError::InvalidOutput);
        };
        if record.is_empty() {
            continue;
        }
        match record[0] {
            b'#' => {
                let line = String::from_utf8_lossy(record);
                if let Some(v) = line.strip_prefix("# branch.oid ") {
                    if v != "(initial)" {
                        if !oid(v) {
                            return Err(GitError::InvalidOutput);
                        }
                        head = Some(v.to_owned());
                    }
                } else if let Some(v) = line.strip_prefix("# branch.head ") {
                    branch_opt = (v != "(detached)").then(|| v.to_owned());
                    branch_display = if v == "(detached)" {
                        "Detached HEAD".into()
                    } else {
                        v.to_owned()
                    };
                } else if let Some(v) = line.strip_prefix("# branch.ab ") {
                    let mut parts = v.split_whitespace();
                    ahead = parts
                        .next()
                        .and_then(|s| s.strip_prefix('+'))
                        .and_then(|s| s.parse().ok());
                    behind = parts
                        .next()
                        .and_then(|s| s.strip_prefix('-'))
                        .and_then(|s| s.parse().ok());
                }
            }
            b'!' if include_ignored => {
                let raw = record.get(2..).ok_or(GitError::InvalidOutput)?;
                let path = path_from_bytes(raw.strip_suffix(b"/").unwrap_or(raw))?;
                relative_path(&path)?;
                ignored.push(root.join(path));
            }
            b'!' => {}
            b'?' => {
                if entries_capped {
                    continue;
                }
                let path = path_from_bytes(record.get(2..).ok_or(GitError::InvalidOutput)?)?;
                relative_path(&path)?;
                if entries.len() == MAX_STATUS_ENTRIES {
                    truncated = true;
                    entries_capped = true;
                    continue;
                }
                entries.push(GitEntry {
                    path: root.join(&path),
                    relative_path: path,
                    original_path: None,
                    index_status: '?',
                    worktree_status: '?',
                    untracked: true,
                    conflicted: false,
                    line_stats: None,
                    staged_stats: None,
                    working_stats: None,
                });
            }
            kind @ (b'1' | b'2' | b'u') => {
                if record.len() < 6 || record[1] != b' ' || record[4] != b' ' {
                    return Err(GitError::InvalidOutput);
                }
                let fields = match kind {
                    b'1' => 9,
                    b'2' => 10,
                    _ => 11,
                };
                let raw = record
                    .splitn(fields, |&b| b == b' ')
                    .nth(fields - 1)
                    .ok_or(GitError::InvalidOutput)?;
                let path = path_from_bytes(raw)?;
                relative_path(&path)?;
                let original_path = if kind == b'2' {
                    let Some(orig) = records.next().and_then(|r| r.strip_suffix(&[0])) else {
                        if truncated {
                            break;
                        }
                        return Err(GitError::InvalidOutput);
                    };
                    let orig = path_from_bytes(orig)?;
                    relative_path(&orig)?;
                    Some(root.join(orig))
                } else {
                    None
                };
                if entries_capped {
                    continue;
                }
                if entries.len() == MAX_STATUS_ENTRIES {
                    truncated = true;
                    entries_capped = true;
                    continue;
                }
                let code = |b: u8| if b == b'.' { ' ' } else { char::from(b) };
                entries.push(GitEntry {
                    path: root.join(&path),
                    relative_path: path,
                    original_path,
                    index_status: code(record[2]),
                    worktree_status: code(record[3]),
                    untracked: false,
                    conflicted: kind == b'u',
                    line_stats: None,
                    staged_stats: None,
                    working_stats: None,
                });
            }
            _ => return Err(GitError::InvalidOutput),
        }
    }

    Ok(StatusV2 {
        status: GitStatus {
            branch: branch_display,
            entries,
            truncated,
            ignored,
        },
        head,
        branch: branch_opt,
        ahead,
        behind,
    })
}

fn count_text_lines(path: &Path) -> Option<usize> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > super::project_files::MAX_TEXT_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .ok()?
        .take(super::project_files::MAX_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > super::project_files::MAX_TEXT_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}'))
    {
        return None;
    }
    Some(text.lines().count())
}

fn repository_toplevel(project_root: &Path) -> Result<PathBuf, GitError> {
    let repo = checked_output(run_git(
        project_root,
        &args(&["rev-parse", "--show-toplevel"]),
    )?)?;
    fs_root(&path_from_bytes(
        repo.bytes.strip_suffix(b"\n").unwrap_or(&repo.bytes),
    )?)
}

fn read_status_v2_raw(
    project_root: &Path,
    repository_root: &Path,
    include_ignored: bool,
) -> Result<StatusV2, GitError> {
    let mut arguments = args(&[
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=all",
    ]);
    if include_ignored {
        arguments.push("--ignored=matching".into());
    }
    arguments.extend(args(&["--", "."]));
    let output = checked_output(run_git(project_root, &arguments)?)?;
    let mut parsed = parse_status_v2(
        repository_root,
        &output.bytes,
        output.truncated,
        include_ignored,
    )?;
    if project_root != repository_root {
        parsed
            .status
            .entries
            .retain(|e| e.path.starts_with(project_root));
        for entry in &mut parsed.status.entries {
            entry.relative_path = entry
                .path
                .strip_prefix(project_root)
                .map_err(|_| GitError::InvalidPath)?
                .to_path_buf();
        }
        parsed
            .status
            .ignored
            .retain(|p| p.starts_with(project_root));
    }
    Ok(parsed)
}

/// Porcelain status only: no ignored scan, no numstat, no untracked disk reads.
fn read_status_light_in(
    project_root: &Path,
    repository_root: &Path,
) -> Result<GitStatus, GitError> {
    read_status_v2_raw(project_root, repository_root, false).map(|v2| v2.status)
}

fn populate_stats_and_index(
    project_root: &Path,
    repository_root: &Path,
    status: &mut GitStatus,
    want_index: bool,
) -> Result<Vec<u8>, String> {
    let has_unstaged = status
        .entries
        .iter()
        .any(|e| !e.untracked && !e.conflicted && e.unstaged());
    let has_staged = status
        .entries
        .iter()
        .any(|e| !e.untracked && !e.conflicted && e.staged());
    let need_index = want_index
        && (status.truncated
            || project_root != repository_root
            || status.entries.iter().any(|e| e.staged() || e.conflicted));
    let (working_stats, staged_stats, index) = if has_unstaged || has_staged || need_index {
        thread::scope(|scope| {
            let working = has_unstaged.then(|| scope.spawn(|| read_numstat(project_root, false)));
            let staged = has_staged.then(|| scope.spawn(|| read_numstat(project_root, true)));
            let index =
                need_index.then(|| scope.spawn(|| workflow::index_snapshot(repository_root)));
            (
                working.map_or(Ok(HashMap::new()), |h| {
                    h.join().unwrap_or(Err(GitError::ReadFailed))
                }),
                staged.map_or(Ok(HashMap::new()), |h| {
                    h.join().unwrap_or(Err(GitError::ReadFailed))
                }),
                index.map_or(Ok(Vec::new()), |h| {
                    h.join()
                        .unwrap_or_else(|_| Err(GitError::ReadFailed.to_string()))
                }),
            )
        })
    } else {
        (Ok(HashMap::new()), Ok(HashMap::new()), Ok(Vec::new()))
    };
    let index = index?;
    for entry in &mut status.entries {
        if entry.untracked {
            if let Some(additions) = count_text_lines(&entry.path) {
                let stats = GitLineStats {
                    additions,
                    deletions: 0,
                };
                entry.working_stats = Some(stats);
                entry.line_stats = Some(stats);
            }
            continue;
        }
        if entry.conflicted {
            continue;
        }
        let working = working_stats
            .as_ref()
            .ok()
            .and_then(|s| s.get(&entry.relative_path))
            .copied()
            .flatten();
        let staged = staged_stats
            .as_ref()
            .ok()
            .and_then(|s| s.get(&entry.relative_path))
            .copied()
            .flatten();
        entry.working_stats = working;
        entry.staged_stats = staged;
        entry.line_stats = match (entry.unstaged(), entry.staged()) {
            (true, true) => working.zip(staged).map(|(w, s)| GitLineStats {
                additions: w.additions + s.additions,
                deletions: w.deletions + s.deletions,
            }),
            (true, false) => working,
            (false, true) => staged,
            (false, false) => Some(GitLineStats::default()),
        };
    }
    Ok(index)
}

#[cfg(test)]
pub(crate) fn read_status(root: &Path) -> Result<GitStatus, GitError> {
    let project_root = fs_root(root)?;
    let repository_root = repository_toplevel(&project_root)?;
    let mut status = read_status_v2_raw(&project_root, &repository_root, true)?.status;
    let _ = populate_stats_and_index(&project_root, &repository_root, &mut status, false);
    Ok(status)
}

/// Reads status, ignored paths, local branches, and repository metadata concurrently via
/// porcelain v2, skipping `index_snapshot` and `numstat` spawns when nothing is staged/dirty.
pub(crate) fn read_panel_snapshot(
    root: &Path,
) -> Result<(GitStatus, Vec<String>, workflow::Repository), (bool, String)> {
    let project_root = fs_root(root).map_err(|e| (false, e.to_string()))?;
    let repository_root = repository_toplevel(&project_root)
        .map_err(|e| (e == GitError::NotRepository, e.to_string()))?;
    let (v2, branch_info, remotes) = thread::scope(|scope| {
        let status = scope.spawn(|| read_status_v2_raw(&project_root, &repository_root, true));
        let branches = scope.spawn(|| workflow::branches_and_upstreams(&repository_root));
        let remotes = scope.spawn(|| workflow::read_remotes(&repository_root));
        (
            status.join().unwrap_or(Err(GitError::ReadFailed)),
            branches
                .join()
                .unwrap_or_else(|_| Err(GitError::ReadFailed.to_string())),
            remotes
                .join()
                .unwrap_or_else(|_| Err(GitError::ReadFailed.to_string())),
        )
    });
    let mut v2 = v2.map_err(|e| (e == GitError::NotRepository, e.to_string()))?;
    let (branches, mut upstreams) = branch_info.map_err(|e| (false, e))?;
    let remotes = remotes.map_err(|e| (false, e))?;
    let index = populate_stats_and_index(&project_root, &repository_root, &mut v2.status, true)
        .map_err(|e| (false, e))?;
    let upstream = v2.branch.as_deref().and_then(|name| upstreams.remove(name));
    let repository = workflow::Repository {
        root: repository_root,
        branch: v2.branch,
        head: v2.head,
        upstream,
        remotes,
        ahead: v2.ahead,
        behind: v2.behind,
        index,
    };
    Ok((v2.status, branches, repository))
}

fn read_numstat(
    root: &Path,
    staged: bool,
) -> Result<HashMap<PathBuf, Option<GitLineStats>>, GitError> {
    let mut arguments = args(&[
        "diff",
        "--numstat",
        "-z",
        "--relative",
        "--no-ext-diff",
        "--no-textconv",
    ]);
    if staged {
        arguments.push("--cached".into());
    }
    arguments.extend(args(&["--", "."]));
    let output = checked_output(run_git(root, &arguments)?)?;
    if output.truncated {
        return Err(GitError::InvalidOutput);
    }
    parse_numstat(&output.bytes)
}

fn parse_numstat(bytes: &[u8]) -> Result<HashMap<PathBuf, Option<GitLineStats>>, GitError> {
    let mut records = bytes.split_inclusive(|b| *b == 0);
    let mut result = HashMap::new();
    while let Some(record) = records.next() {
        let record = record.strip_suffix(&[0]).ok_or(GitError::InvalidOutput)?;
        let mut fields = record.splitn(3, |b| *b == b'\t');
        let additions = fields.next().ok_or(GitError::InvalidOutput)?;
        let deletions = fields.next().ok_or(GitError::InvalidOutput)?;
        let mut path = fields.next().ok_or(GitError::InvalidOutput)?;
        if path.is_empty() {
            // In -z mode Git emits renamed paths as a separate old/new pair.
            let old = records
                .next()
                .and_then(|r| r.strip_suffix(&[0]))
                .ok_or(GitError::InvalidOutput)?;
            relative_path(&path_from_bytes(old)?)?;
            path = records
                .next()
                .and_then(|r| r.strip_suffix(&[0]))
                .ok_or(GitError::InvalidOutput)?;
        }
        let path = path_from_bytes(path)?;
        relative_path(&path)?;
        let stats = if additions == b"-" && deletions == b"-" {
            None
        } else {
            let num = |v| {
                std::str::from_utf8(v)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or(GitError::InvalidOutput)
            };
            Some(GitLineStats {
                additions: num(additions)?,
                deletions: num(deletions)?,
            })
        };
        result.insert(path, stats);
    }
    Ok(result)
}

fn fs_root(root: &Path) -> Result<PathBuf, GitError> {
    let path = std::fs::canonicalize(root).map_err(|_| GitError::ReadFailed)?;
    Ok(super::paths::without_windows_verbatim_prefix(&path))
}

pub(crate) fn file_diff(root: &Path, path: &Path, kind: DiffKind) -> Result<GitDiff, GitError> {
    let root = fs_root(root)?;
    let path = super::paths::without_windows_verbatim_prefix(path);
    let path = if path.is_absolute() {
        path.strip_prefix(&root)
            .map_err(|_| GitError::InvalidPath)?
    } else {
        path.as_path()
    };
    relative_path(path)?;
    let mut arguments = diff_base_args(&["diff"]);
    if kind == DiffKind::Staged {
        arguments.push("--cached".into());
    }
    arguments.push("--".into());
    arguments.push(literal(path));
    let output = checked_output(run_git(&root, &arguments)?)?;
    Ok(GitDiff {
        text: String::from_utf8_lossy(&output.bytes).into_owned(),
        truncated: output.truncated,
    })
}

pub(crate) fn untracked_diff(root: &Path, path: &Path) -> Result<GitDiff, GitError> {
    match super::project_files::load_text_file(root, path) {
        Ok(snapshot) => {
            let lines: Vec<_> = snapshot.text.lines().collect();
            let mut text = format!("@@ -0,0 +1,{} @@\n", lines.len());
            for line in lines {
                text.push('+');
                text.push_str(line);
                text.push('\n');
            }
            Ok(GitDiff {
                text,
                truncated: false,
            })
        }
        Err(super::project_files::FileError::NotText) => Ok(GitDiff {
            text: "Binary files differ\n".into(),
            truncated: false,
        }),
        Err(super::project_files::FileError::TooLarge) => Ok(GitDiff {
            text: "Diff truncated: file exceeds the 2 MiB preview limit.\n".into(),
            truncated: true,
        }),
        Err(_) => Err(GitError::ReadFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

    struct TestRepository(PathBuf);
    impl Drop for TestRepository {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn parse_v2(root: &Path, bytes: &[u8], truncated: bool) -> Result<GitStatus, GitError> {
        parse_status_v2(root, bytes, truncated, true).map(|v2| v2.status)
    }

    #[test]
    fn ignored_paths_strip_directory_slashes_and_drop_truncated_tails() {
        let root = Path::new("project");
        let v2 = parse_v2(
            root,
            b"# branch.head main\0! target/\0! notes.log\0! partial",
            true,
        )
        .unwrap();
        assert_eq!(v2.ignored, [root.join("target"), root.join("notes.log")]);
        assert!(parse_v2(root, b"! ../escape\0", false).is_err());
    }

    #[test]
    fn filtered_tree_retains_ancestors_and_counts_hidden_descendants() {
        let status = parse_v2(
            Path::new("project"),
            b"# branch.head main\x001 MM N... 100644 100644 100644 a b src/app/a.rs\x001 .M N... 100644 100644 100644 a b src/app/b.rs\x001 .M N... 100644 100644 100644 a b docs/guide.md\0",
            false,
        ).unwrap();
        let mut collapsed = HashSet::from([(DiffKind::WorkingTree, PathBuf::from("src/app"))]);
        let rows = change_rows(&status, &collapsed);
        assert_eq!(rows[0].kind, DiffKind::Staged);
        let folder = rows
            .iter()
            .find(|r| r.kind == DiffKind::WorkingTree && r.path == Path::new("src/app"))
            .unwrap();
        assert_eq!((folder.count, folder.label.as_str()), (2, "src/app"));
        assert!(
            !rows
                .iter()
                .any(|r| r.path == Path::new("src") || r.path == Path::new("src/app/b.rs"))
        );
        collapsed.clear();
        let filtered = filtered_change_rows(&status, &collapsed, "a.rs");
        assert_eq!(filtered.iter().filter(|r| r.entry.is_some()).count(), 2);
        assert!(filtered.iter().any(|r| r.path == Path::new("src/app")));
        assert!(!filtered.iter().any(|r| r.path == Path::new("docs")));
    }

    #[test]
    fn single_child_folder_chains_merge_into_one_row() {
        let status = parse_v2(
            Path::new("project"),
            b"# branch.head main\x001 .M N... 100644 100644 100644 a b src/main.rs\x001 .M N... 100644 100644 100644 a b src/services/a.rs\x001 .M N... 100644 100644 100644 a b src/views/terminal/diff.rs\0",
            false,
        ).unwrap();
        let rows = change_rows(&status, &HashSet::new());
        let labels: Vec<_> = rows.iter().map(|r| (r.depth, r.label.as_str())).collect();
        assert_eq!(
            labels,
            [
                (0, ""),
                (1, "src"),
                (2, "services"),
                (3, "a.rs"),
                (2, "views/terminal"),
                (3, "diff.rs"),
                (2, "main.rs")
            ]
        );
        assert_eq!(rows[4].path, Path::new("src/views/terminal"));
    }

    #[test]
    fn tree_groups_staging_and_preserves_deleted_paths() {
        let status = parse_v2(
            Path::new("project"),
            b"# branch.head main\x001 MM N... 100644 100644 100644 a b src/a.rs\x001 .D N... 100644 100644 000000 a b src/gone.rs\0? new.txt\0",
            false,
        ).unwrap();
        let mut collapsed = HashSet::new();
        let rows = change_rows(&status, &collapsed);
        assert_eq!(rows.iter().filter(|r| r.entry == Some(0)).count(), 2);
        assert!(rows.iter().any(|r| r.path == Path::new("src/gone.rs")));
        collapsed.insert((DiffKind::WorkingTree, PathBuf::from("src")));
        let rows = change_rows(&status, &collapsed);
        assert!(!rows.iter().any(|r| r.path == Path::new("src/gone.rs")));
        assert!(
            rows.iter()
                .any(|r| r.kind == DiffKind::Staged && r.path == Path::new("src/a.rs"))
        );
    }

    #[test]
    fn project_totals_require_counts_for_every_changed_file() {
        let mut status = parse_v2(
            Path::new("project"),
            b"# branch.head main\x001 .M N... 100644 100644 100644 a b a.rs\x001 .M N... 100644 100644 100644 a b b.rs\0",
            false,
        ).unwrap();
        status.entries[0].line_stats = Some(GitLineStats {
            additions: 12,
            deletions: 4,
        });
        assert_eq!(status.line_stats(), None);
        status.entries[1].line_stats = Some(GitLineStats {
            additions: 6,
            deletions: 2,
        });
        assert_eq!(
            status.line_stats(),
            Some(GitLineStats {
                additions: 18,
                deletions: 6
            })
        );
        status.truncated = true;
        assert_eq!(status.line_stats(), None);
        status.truncated = false;
        status.entries[1].line_stats = Some(GitLineStats {
            additions: usize::MAX,
            deletions: 2,
        });
        assert_eq!(status.line_stats(), None);
    }

    #[test]
    fn numstat_preserves_special_paths_and_distinguishes_binary_files() {
        let stats = parse_numstat(
            b"12\t4\tsrc/a\tfile.rs\0-\t-\timage.png\x000\t0\t\0old.rs\0new\nname.rs\0",
        )
        .unwrap();
        assert_eq!(
            stats[Path::new("src/a\tfile.rs")],
            Some(GitLineStats {
                additions: 12,
                deletions: 4
            })
        );
        assert_eq!(stats[Path::new("image.png")], None);
        assert_eq!(
            stats[Path::new("new\nname.rs")],
            Some(GitLineStats::default())
        );
        assert!(parse_numstat(b"2\t1\tpartial").is_err());
        assert!(parse_numstat(b"2\t1\t../outside\0").is_err());
        assert!(parse_numstat(b"2\t1\t\0old\0").is_err());
    }

    #[test]
    fn branch_switch_preserves_conflicting_local_changes() {
        let root = std::env::temp_dir().join(format!(
            "zeod-branches-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = TestRepository(root);
        let init = run_git(
            &root.0,
            &args(&["init", "--quiet", "--initial-branch=main", "--template="]),
        );
        if matches!(init, Err(GitError::Unavailable)) {
            return;
        }
        assert!(init.unwrap().success);
        std::fs::write(root.0.join("file.txt"), "main\n").unwrap();
        assert!(
            run_git(&root.0, &args(&["add", "file.txt"]))
                .unwrap()
                .success
        );
        let commit = [
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ];
        assert!(run_git(&root.0, &args(&commit)).unwrap().success);
        assert!(
            run_git(&root.0, &args(&["branch", "feature/nested"]))
                .unwrap()
                .success
        );
        assert!(
            branches(&root.0)
                .unwrap()
                .contains(&"feature/nested".to_owned())
        );
        switch_branch(&root.0, "feature/nested").unwrap();
        std::fs::write(root.0.join("file.txt"), "feature\n").unwrap();
        assert!(
            run_git(&root.0, &args(&["add", "file.txt"]))
                .unwrap()
                .success
        );
        assert!(run_git(&root.0, &args(&commit)).unwrap().success);
        switch_branch(&root.0, "main").unwrap();
        std::fs::write(root.0.join("file.txt"), "unsaved on disk\n").unwrap();
        assert_eq!(
            switch_branch(&root.0, "feature/nested"),
            Err(GitError::SwitchFailed)
        );
        assert_eq!(
            std::fs::read_to_string(root.0.join("file.txt")).unwrap(),
            "unsaved on disk\n"
        );
        assert_eq!(read_status(&root.0).unwrap().branch, "main");
        assert_eq!(
            switch_branch(&root.0, "--discard-changes"),
            Err(GitError::InvalidPath)
        );
    }

    #[test]
    fn porcelain_paths_are_nul_delimited_and_renames_keep_both_names() {
        let root = Path::new("project");
        let oid = "a".repeat(40);
        let raw = format!(
            "# branch.oid {oid}\0# branch.head main\0# branch.ab +2 -1\01 .M N... 100644 100644 100644 a b a file.txt\02 R. N... 100644 100644 100644 a b R100 new\nname.txt\0old\tname.txt\0? --new.txt\0u UU N... 100644 100644 100644 100644 a b c conflict.txt\0"
        );
        let v2 = parse_status_v2(root, raw.as_bytes(), false, true).unwrap();
        assert_eq!(
            (
                v2.head.as_deref(),
                v2.branch.as_deref(),
                v2.ahead,
                v2.behind
            ),
            (Some(oid.as_str()), Some("main"), Some(2), Some(1))
        );
        let status = v2.status;
        assert_eq!((status.branch.as_str(), status.entries.len()), ("main", 4));
        assert!(status.entries[0].unstaged() && !status.entries[0].staged());
        assert_eq!(status.entries[1].relative_path, Path::new("new\nname.txt"));
        assert_eq!(
            status.entries[1].original_path,
            Some(root.join("old\tname.txt"))
        );
        assert!(
            status.entries[1].staged()
                && status.entries[2].untracked
                && status.entries[3].conflicted
        );
    }

    #[test]
    fn unborn_branches_and_truncated_records_are_handled() {
        let v2 = parse_status_v2(
            Path::new("project"),
            b"# branch.oid (initial)\0# branch.head trunk\0? complete\x002 R. N... 100644 100644 100644 a b R100 incomplete\0partial",
            true, true,
        ).unwrap();
        assert_eq!(
            (
                v2.head,
                v2.status.branch.as_str(),
                v2.status.entries.len(),
                v2.status.truncated
            ),
            (None, "trunk", 1, true)
        );
        assert_eq!(
            parse_v2(Path::new("project"), b"1 .M partial", false),
            Err(GitError::InvalidOutput)
        );
        assert_eq!(
            parse_v2(
                Path::new("project"),
                b"1 .M N... 100644 100644 100644 a b ../outside\0",
                false
            ),
            Err(GitError::InvalidPath)
        );
    }

    #[test]
    fn bounded_pipe_reads_stop_at_the_limit() {
        let exceeded = AtomicBool::new(false);
        assert_eq!(
            read_pipe(&b"123456789"[..], 5, &exceeded).unwrap(),
            b"12345"
        );
        assert!(exceeded.load(Ordering::Acquire));
    }

    #[test]
    fn status_entry_count_is_bounded_without_corrupting_paths() {
        let mut bytes = b"# branch.head fixture\0".to_vec();
        for index in 0..=MAX_STATUS_ENTRIES {
            bytes.extend_from_slice(format!("? file-{index}\0").as_bytes());
        }
        let status = parse_v2(Path::new("project"), &bytes, false).unwrap();
        assert_eq!(
            (status.entries.len(), status.truncated),
            (MAX_STATUS_ENTRIES, true)
        );
    }

    #[test]
    fn reads_staged_and_worktree_diffs_in_a_synthetic_nested_project_without_changing_index() {
        let root = std::env::temp_dir().join(format!(
            "zeod-git-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = TestRepository(root);
        let init = run_git(
            &root.0,
            &args(&["init", "--quiet", "--initial-branch=fixture", "--template="]),
        );
        if matches!(init, Err(GitError::Unavailable)) {
            return;
        }
        assert!(init.unwrap().success);
        assert!(
            run_git(
                &root.0,
                &args(&["config", "--local", "diff.suppressBlankEmpty", "true"])
            )
            .unwrap()
            .success
        );
        let config = std::fs::read(root.0.join(".git/config")).unwrap();
        let project = root.0.join("nested");
        std::fs::create_dir(&project).unwrap();
        let file = project.join("a[1].txt");
        std::fs::write(&file, b"baseline\n\ncontext\n").unwrap();
        assert!(
            run_git(&root.0, &args(&["add", "--", "nested/a[1].txt"]))
                .unwrap()
                .success
        );
        std::fs::write(&file, b"edited\n\ncontext\n").unwrap();
        std::fs::write(project.join("a1.txt"), b"unrelated\n").unwrap();
        std::fs::write(root.0.join("outside.txt"), b"outside project\n").unwrap();
        let index = std::fs::read(root.0.join(".git/index")).unwrap();
        let status = read_status(&project).unwrap();
        assert_eq!(
            (status.branch.as_str(), status.entries.len()),
            ("fixture", 2)
        );
        assert!(
            status
                .entries
                .iter()
                .all(|e| e.relative_path != Path::new("outside.txt"))
        );
        let tracked = status
            .entries
            .iter()
            .find(|e| e.relative_path == Path::new("a[1].txt"))
            .unwrap();
        assert!(tracked.staged() && tracked.unstaged());
        assert_eq!(
            tracked.line_stats,
            Some(GitLineStats {
                additions: 4,
                deletions: 1
            })
        );
        assert!(
            status
                .entries
                .iter()
                .filter(|e| e.untracked)
                .all(|e| e.line_stats
                    == Some(GitLineStats {
                        additions: 1,
                        deletions: 0
                    }))
        );
        assert!(
            file_diff(&project, &tracked.path, DiffKind::Staged)
                .unwrap()
                .text
                .contains("+baseline")
        );
        let worktree = file_diff(&project, &tracked.path, DiffKind::WorkingTree).unwrap();
        assert!(
            worktree.text.contains("-baseline")
                && worktree.text.contains("+edited")
                && worktree.text.contains("\n \n context\n")
        );
        assert!(!worktree.text.contains("unrelated"));
        assert_eq!(std::fs::read(root.0.join(".git/index")).unwrap(), index);
        assert_eq!(std::fs::read(root.0.join(".git/config")).unwrap(), config);
    }
}
