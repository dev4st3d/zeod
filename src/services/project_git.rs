//! Bounded Git inspection and explicit, non-forced local branch switching.

use std::collections::HashMap;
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
            Self::ReadFailed => {
                "Git could not read this project. Check its permissions and refresh."
            }
            Self::TimedOut => "Git took too long to respond. Try refreshing this project.",
            Self::InvalidPath => "Choose a file inside this project to view its changes.",
            Self::InvalidOutput => {
                "Git returned an unreadable status. Try refreshing this project."
            }
            Self::SwitchFailed => "Could not switch branches. Commit or stash conflicting changes and check whether the branch is open in another worktree.",
        })
    }
}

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
    if output.success {
        Ok(())
    } else {
        Err(GitError::SwitchFailed)
    }
}

/// Create and switch to a new local branch at HEAD (including unborn repositories).
pub(crate) fn create_branch(root: &Path, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Write a branch name first.".into());
    }
    if name.starts_with('-') || name.chars().any(char::is_control) {
        return Err("Choose a valid branch name.".into());
    }
    let valid = run_git(root, &args(&["check-ref-format", "--branch", name]))
        .map_err(|error| error.to_string())?
        .success;
    if !valid {
        return Err("Choose a valid branch name.".into());
    }
    if branches(root)
        .map_err(|error| error.to_string())?
        .iter()
        .any(|existing| existing == name)
    {
        return Err("A branch with that name already exists.".into());
    }
    // `checkout -b` creates a branch on both normal and unborn repositories without hooks.
    let output = run_git(
        root,
        &args(&["-c", "core.hooksPath=/dev/null", "checkout", "-b", name]),
    )
    .map_err(|error| error.to_string())?;
    if output.success {
        Ok(())
    } else {
        Err("Could not create that branch. Check the name and repository state, then retry.".into())
    }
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
    collapsed: &std::collections::HashSet<(DiffKind, PathBuf)>,
) -> Vec<ChangeRow> {
    filtered_change_rows(status, collapsed, "")
}

pub(crate) fn filtered_change_rows(
    status: &GitStatus,
    collapsed: &std::collections::HashSet<(DiffKind, PathBuf)>,
    query: &str,
) -> Vec<ChangeRow> {
    let query = query.trim().to_lowercase().replace('\\', "/");
    #[derive(Default)]
    struct Node {
        count: usize,
        children: std::collections::BTreeMap<std::ffi::OsString, Node>,
        entry: Option<usize>,
    }
    fn append(
        node: &Node,
        path: &Path,
        depth: usize,
        kind: DiffKind,
        collapsed: &std::collections::HashSet<(DiffKind, PathBuf)>,
        rows: &mut Vec<ChangeRow>,
    ) {
        for directory in [true, false] {
            for (name, child) in &node.children {
                if child.entry.is_none() != directory {
                    continue;
                }
                let mut path = path.join(name);
                let mut label = name.to_string_lossy().into_owned();
                let mut child = child;
                // A folder whose only change lives in one subfolder merges with it,
                // so `views/terminal` takes one row. The row keys on the deepest path.
                while directory && child.children.len() == 1 {
                    let Some((name, only)) = child
                        .children
                        .first_key_value()
                        .filter(|(_, only)| only.entry.is_none())
                    else {
                        break;
                    };
                    path.push(name);
                    label.push('/');
                    label.push_str(&name.to_string_lossy());
                    child = only;
                }
                rows.push(ChangeRow {
                    path: path.clone(),
                    label,
                    depth,
                    kind,
                    entry: child.entry,
                    count: child.count,
                });
                if directory && !collapsed.contains(&(kind, path.clone())) {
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

impl std::error::Error for GitError {}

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
        .arg("--no-pager")
        .args([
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
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW keeps background reads unobtrusive.
    }
    let mut child = ChildGuard(command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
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
            let writer = thread::Builder::new()
                .name("zeod-git-input".into())
                .spawn(move || stdin.write_all(&bytes))
                .map_err(|_| GitError::ReadFailed)?;
            Some(writer)
        }
        None => None,
    };
    let output_exceeded = Arc::new(AtomicBool::new(false));
    let error_exceeded = Arc::new(AtomicBool::new(false));
    let output_reader = thread::Builder::new()
        .name("zeod-git-output".into())
        .spawn({
            let exceeded = Arc::clone(&output_exceeded);
            move || read_pipe(stdout, MAX_OUTPUT_BYTES, &exceeded)
        })
        .map_err(|_| GitError::ReadFailed)?;
    let error_reader = thread::Builder::new()
        .name("zeod-git-error".into())
        .spawn({
            let exceeded = Arc::clone(&error_exceeded);
            move || read_pipe(stderr, 16 * 1024, &exceeded)
        })
        .map_err(|_| GitError::ReadFailed)?;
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
    // A descendant inheriting a pipe must not extend the command deadline.
    // Dropping unfinished handles detaches their readers instead of blocking the UI worker.
    let mut drain_ms = 1u64;
    while !output_reader.is_finished()
        || !error_reader.is_finished()
        || input_writer
            .as_ref()
            .is_some_and(|writer| !writer.is_finished())
    {
        if started.elapsed() >= timeout {
            return Err(GitError::TimedOut);
        }
        thread::sleep(Duration::from_millis(drain_ms));
        drain_ms = (drain_ms * 2).min(10);
    }
    let bytes = output_reader
        .join()
        .map_err(|_| GitError::ReadFailed)?
        .map_err(|_| GitError::ReadFailed)?;
    let stderr = error_reader
        .join()
        .map_err(|_| GitError::ReadFailed)?
        .map_err(|_| GitError::ReadFailed)?;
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
    values.iter().map(|value| OsString::from(*value)).collect()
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
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(GitError::InvalidPath);
    }
    Ok(())
}

fn parse_status(root: &Path, bytes: &[u8], mut truncated: bool) -> Result<GitStatus, GitError> {
    let mut records = bytes.split_inclusive(|byte| *byte == 0);
    let mut branch = String::from("Detached HEAD");
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        let Some(record) = record.strip_suffix(&[0]) else {
            if truncated {
                break;
            }
            return Err(GitError::InvalidOutput);
        };
        if let Some(header) = record.strip_prefix(b"## ") {
            let header = String::from_utf8_lossy(header);
            branch = header
                .strip_prefix("No commits yet on ")
                .or_else(|| header.strip_prefix("Initial commit on "))
                .unwrap_or(&header)
                .split("...")
                .next()
                .unwrap_or("Detached HEAD")
                .to_owned();
            if branch.starts_with("HEAD (") {
                branch = "Detached HEAD".into();
            }
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(GitError::InvalidOutput);
        }
        let path = path_from_bytes(&record[3..])?;
        relative_path(&path)?;
        let index_status = char::from(record[0]);
        let worktree_status = char::from(record[1]);
        let renamed = matches!(index_status, 'R' | 'C') || matches!(worktree_status, 'R' | 'C');
        let original_path = if renamed {
            let Some(original) = records.next().and_then(|record| record.strip_suffix(&[0])) else {
                if truncated {
                    break;
                }
                return Err(GitError::InvalidOutput);
            };
            let original = path_from_bytes(original)?;
            relative_path(&original)?;
            Some(root.join(original))
        } else {
            None
        };
        if entries.len() == MAX_STATUS_ENTRIES {
            truncated = true;
            break;
        }
        entries.push(GitEntry {
            path: root.join(&path),
            relative_path: path,
            original_path,
            index_status,
            worktree_status,
            untracked: index_status == '?' && worktree_status == '?',
            conflicted: index_status == 'U'
                || worktree_status == 'U'
                || matches!((index_status, worktree_status), ('A', 'A') | ('D', 'D')),
            line_stats: None,
            staged_stats: None,
            working_stats: None,
        });
    }
    Ok(GitStatus {
        branch,
        entries,
        truncated,
        ignored: Vec::new(),
    })
}

fn count_text_lines(path: &Path) -> Option<usize> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file()
        || metadata.len() > super::project_files::MAX_TEXT_BYTES as u64
    {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(super::project_files::MAX_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > super::project_files::MAX_TEXT_BYTES {
        return None;
    }
    let content = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = std::str::from_utf8(content).ok()?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}'))
    {
        return None;
    }
    Some(text.lines().count())
}

fn repository_toplevel(project_root: &Path) -> Result<PathBuf, GitError> {
    let repository = checked_output(run_git(
        project_root,
        &args(&["rev-parse", "--show-toplevel"]),
    )?)?;
    let repository_path = path_from_bytes(
        repository
            .bytes
            .strip_suffix(b"\n")
            .unwrap_or(&repository.bytes),
    )?;
    fs_root(&repository_path)
}

fn read_status_in(
    project_root: &Path,
    repository_root: &Path,
    include_ignored: bool,
) -> Result<GitStatus, GitError> {
    let (output, preloaded_ignored) = if include_ignored {
        thread::scope(|scope| {
            let status_task = scope.spawn(|| {
                checked_output(run_git(
                    project_root,
                    &args(&[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--branch",
                        "--untracked-files=all",
                        "--",
                        ".",
                    ]),
                )?)
            });
            let ignored_task = scope.spawn(|| read_ignored(project_root).unwrap_or_default());
            let output = status_task.join().map_err(|_| GitError::ReadFailed)??;
            let ignored = ignored_task.join().unwrap_or_default();
            Ok::<_, GitError>((output, ignored))
        })?
    } else {
        let output = checked_output(run_git(
            project_root,
            &args(&[
                "status",
                "--porcelain=v1",
                "-z",
                "--branch",
                "--untracked-files=all",
                "--",
                ".",
            ]),
        )?)?;
        (output, Vec::new())
    };
    let mut status = parse_status(repository_root, &output.bytes, output.truncated)?;
    status
        .entries
        .retain(|entry| entry.path.starts_with(project_root));
    for entry in &mut status.entries {
        entry.relative_path = entry
            .path
            .strip_prefix(project_root)
            .map_err(|_| GitError::InvalidPath)?
            .to_path_buf();
    }
    let has_unstaged = status
        .entries
        .iter()
        .any(|entry| !entry.untracked && !entry.conflicted && entry.unstaged());
    let has_staged = status
        .entries
        .iter()
        .any(|entry| !entry.untracked && !entry.conflicted && entry.staged());
    // Skip numstat spawns completely when there are no tracked unstaged/staged changes,
    // and run both sides concurrently when both exist.
    let (working_stats, staged_stats) = match (has_unstaged, has_staged) {
        (false, false) => (Ok(HashMap::new()), Ok(HashMap::new())),
        (true, false) => (read_numstat(project_root, false), Ok(HashMap::new())),
        (false, true) => (Ok(HashMap::new()), read_numstat(project_root, true)),
        (true, true) => thread::scope(|scope| {
            let working = scope.spawn(|| read_numstat(project_root, false));
            let staged = scope.spawn(|| read_numstat(project_root, true));
            (
                working.join().unwrap_or(Err(GitError::ReadFailed)),
                staged.join().unwrap_or(Err(GitError::ReadFailed)),
            )
        }),
    };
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
        entry.working_stats = working_stats
            .as_ref()
            .ok()
            .and_then(|stats| stats.get(&entry.relative_path))
            .copied()
            .flatten();
        entry.staged_stats = staged_stats
            .as_ref()
            .ok()
            .and_then(|stats| stats.get(&entry.relative_path))
            .copied()
            .flatten();
        let mut total = GitLineStats::default();
        let mut complete = true;
        for (needed, stats) in [
            (entry.unstaged(), &working_stats),
            (entry.staged(), &staged_stats),
        ] {
            if !needed {
                continue;
            }
            match stats {
                Ok(stats) => match stats.get(&entry.relative_path) {
                    Some(Some(lines)) => {
                        total.additions += lines.additions;
                        total.deletions += lines.deletions;
                    }
                    Some(None) | None => complete = false,
                },
                Err(_) => complete = false,
            }
        }
        entry.line_stats = complete.then_some(total);
    }
    status.ignored = preloaded_ignored;
    Ok(status)
}

pub(crate) fn read_status(root: &Path) -> Result<GitStatus, GitError> {
    let project_root = fs_root(root)?;
    let repository_root = repository_toplevel(&project_root)?;
    read_status_in(&project_root, &repository_root, true)
}

/// Reads status, local branches, and repository metadata concurrently while sharing
/// a single repository-root check and branch/upstream ref query.
pub(crate) fn read_panel_snapshot(
    root: &Path,
) -> Result<(GitStatus, Vec<String>, workflow::Repository), (bool, String)> {
    let project_root = fs_root(root).map_err(|error| (false, error.to_string()))?;
    let repository_root = repository_toplevel(&project_root)
        .map_err(|error| (error == GitError::NotRepository, error.to_string()))?;
    let (status, ignored, branch_info, repo_parts) = thread::scope(|scope| {
        let status = scope.spawn(|| read_status_in(&project_root, &repository_root, false));
        let ignored = scope.spawn(|| read_ignored(&project_root).unwrap_or_default());
        let branch_info = scope.spawn(|| workflow::branches_and_upstreams(&repository_root));
        let repo_parts = scope.spawn(|| workflow::read_repository_parts(&repository_root));
        (
            status.join().unwrap_or(Err(GitError::ReadFailed)),
            ignored.join().unwrap_or_default(),
            branch_info
                .join()
                .unwrap_or_else(|_| Err(GitError::ReadFailed.to_string())),
            repo_parts
                .join()
                .unwrap_or_else(|_| Err(GitError::ReadFailed.to_string())),
        )
    });
    let mut status =
        status.map_err(|error| (error == GitError::NotRepository, error.to_string()))?;
    status.ignored = ignored;
    let (branches, mut upstreams) = branch_info.map_err(|error| (false, error))?;
    let repository = workflow::finish_repository(
        repository_root,
        repo_parts.map_err(|e| (false, e))?,
        &mut upstreams,
    )
    .map_err(|error| (false, error))?;
    Ok((status, branches, repository))
}

fn read_ignored(root: &Path) -> Result<Vec<PathBuf>, GitError> {
    // `--directory` collapses ignored trees such as `target/` into one record.
    let output = checked_output(run_git(
        root,
        &args(&[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
            "--",
            ".",
        ]),
    )?)?;
    parse_ignored(root, &output.bytes)
}

fn parse_ignored(root: &Path, bytes: &[u8]) -> Result<Vec<PathBuf>, GitError> {
    // Only NUL-terminated records are complete; a truncated tail is dropped.
    bytes
        .split_inclusive(|byte| *byte == 0)
        .filter_map(|record| record.strip_suffix(&[0]))
        .filter(|record| !record.is_empty())
        .map(|record| {
            let path = path_from_bytes(record.strip_suffix(b"/").unwrap_or(record))?;
            relative_path(&path)?;
            Ok(root.join(path))
        })
        .collect()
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
    let mut records = bytes.split_inclusive(|byte| *byte == 0);
    let mut result = HashMap::new();
    while let Some(record) = records.next() {
        let record = record.strip_suffix(&[0]).ok_or(GitError::InvalidOutput)?;
        let mut fields = record.splitn(3, |byte| *byte == b'\t');
        let additions = fields.next().ok_or(GitError::InvalidOutput)?;
        let deletions = fields.next().ok_or(GitError::InvalidOutput)?;
        let path = fields.next().ok_or(GitError::InvalidOutput)?;
        let path = if path.is_empty() {
            // In -z mode Git emits renamed paths as a separate old/new pair.
            let old = records
                .next()
                .and_then(|record| record.strip_suffix(&[0]))
                .ok_or(GitError::InvalidOutput)?;
            relative_path(&path_from_bytes(old)?)?;
            records
                .next()
                .and_then(|record| record.strip_suffix(&[0]))
                .ok_or(GitError::InvalidOutput)?
        } else {
            path
        };
        let path = path_from_bytes(path)?;
        relative_path(&path)?;
        let stats = if additions == b"-" && deletions == b"-" {
            None
        } else {
            let number = |value| {
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|value| value.parse::<usize>().ok())
                    .ok_or(GitError::InvalidOutput)
            };
            Some(GitLineStats {
                additions: number(additions)?,
                deletions: number(deletions)?,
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
    // The side-by-side parser consumes standard unified-diff prefixes, even
    // when the repository normally suppresses blank context indicators.
    let mut arguments = args(&[
        "-c",
        "diff.suppressBlankEmpty=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
        // Whole-file context lets the viewer fold and expand unchanged code
        // locally instead of showing fixed hunk headers.
        FULL_CONTEXT,
    ]);
    if kind == DiffKind::Staged {
        arguments.push("--cached".into());
    }
    arguments.push("--".into());
    // Literal pathspecs prevent filenames containing '*' or ':' from selecting
    // unrelated files. Prefix and path must be one argument.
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

    #[test]
    fn ignored_paths_strip_directory_slashes_and_drop_truncated_tails() {
        let root = Path::new("project");
        assert_eq!(
            parse_ignored(root, b"target/\0notes.log\0partial").unwrap(),
            [root.join("target"), root.join("notes.log")]
        );
        assert!(parse_ignored(root, b"../escape\0").is_err());
    }

    #[test]
    fn filtered_tree_retains_ancestors_and_counts_hidden_descendants() {
        let status = parse_status(
            Path::new("project"),
            b"## main\0MM src/app/a.rs\0 M src/app/b.rs\0 M docs/guide.md\0",
            false,
        )
        .unwrap();
        let mut collapsed = std::collections::HashSet::new();
        collapsed.insert((DiffKind::WorkingTree, PathBuf::from("src/app")));
        let rows = change_rows(&status, &collapsed);
        assert_eq!(rows[0].kind, DiffKind::Staged);
        let folder = rows
            .iter()
            .find(|r| r.kind == DiffKind::WorkingTree && r.path == Path::new("src/app"))
            .unwrap();
        assert_eq!((folder.count, folder.label.as_str()), (2, "src/app"));
        assert!(!rows.iter().any(|r| r.path == Path::new("src")));
        assert!(!rows.iter().any(|r| r.path == Path::new("src/app/b.rs")));
        let filtered = filtered_change_rows(&status, &std::collections::HashSet::new(), "a.rs");
        assert_eq!(filtered.iter().filter(|r| r.entry.is_some()).count(), 2);
        assert!(filtered.iter().any(|r| r.path == Path::new("src/app")));
        assert!(!filtered.iter().any(|r| r.path == Path::new("docs")));
    }

    #[test]
    fn single_child_folder_chains_merge_into_one_row() {
        let status = parse_status(
            Path::new("project"),
            b"## main\0 M src/main.rs\0 M src/services/a.rs\0 M src/views/terminal/diff.rs\0",
            false,
        )
        .unwrap();
        let rows = change_rows(&status, &std::collections::HashSet::new());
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
                (2, "main.rs"),
            ]
        );
        assert_eq!(rows[4].path, Path::new("src/views/terminal"));
    }

    #[test]
    fn tree_groups_staging_and_preserves_deleted_paths() {
        let status = parse_status(
            Path::new("project"),
            b"## main\0MM src/a.rs\0 D src/gone.rs\0?? new.txt\0",
            false,
        )
        .unwrap();
        let mut collapsed = std::collections::HashSet::new();
        let rows = change_rows(&status, &collapsed);
        assert_eq!(rows.iter().filter(|row| row.entry == Some(0)).count(), 2);
        assert!(rows.iter().any(|row| row.path == Path::new("src/gone.rs")));
        collapsed.insert((DiffKind::WorkingTree, PathBuf::from("src")));
        let rows = change_rows(&status, &collapsed);
        assert!(!rows.iter().any(|row| row.path == Path::new("src/gone.rs")));
        assert!(
            rows.iter()
                .any(|row| row.kind == DiffKind::Staged && row.path == Path::new("src/a.rs"))
        );
    }

    #[test]
    fn project_totals_require_counts_for_every_changed_file() {
        let mut status =
            parse_status(Path::new("project"), b"## main\0 M a.rs\0 M b.rs\0", false).unwrap();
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

    struct TestRepository(PathBuf);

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

    impl Drop for TestRepository {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn porcelain_paths_are_nul_delimited_and_renames_keep_both_names() {
        let root = Path::new("project");
        let status = parse_status(root, b"## main...origin/main [ahead 1]\0 M a file.txt\0R  new\nname.txt\0old\tname.txt\0?? --new.txt\0UU conflict.txt\0", false).unwrap();
        assert_eq!(status.branch, "main");
        assert_eq!(status.entries.len(), 4);
        assert!(status.entries[0].unstaged());
        assert!(!status.entries[0].staged());
        assert_eq!(status.entries[1].relative_path, Path::new("new\nname.txt"));
        assert_eq!(
            status.entries[1].original_path,
            Some(root.join("old\tname.txt"))
        );
        assert!(status.entries[1].staged());
        assert!(status.entries[2].untracked);
        assert!(status.entries[3].conflicted);
    }

    #[test]
    fn unborn_branches_and_truncated_records_are_handled() {
        let status = parse_status(
            Path::new("project"),
            b"## No commits yet on trunk\0?? complete\0R  incomplete\0partial",
            true,
        )
        .unwrap();
        assert_eq!(status.branch, "trunk");
        assert_eq!(status.entries.len(), 1);
        assert!(status.truncated);
        assert_eq!(
            parse_status(Path::new("project"), b" M partial", false),
            Err(GitError::InvalidOutput)
        );
        assert_eq!(
            parse_status(Path::new("project"), b" M ../outside\0", false),
            Err(GitError::InvalidPath)
        );
    }

    #[test]
    fn bounded_pipe_reads_stop_at_the_limit() {
        let exceeded = AtomicBool::new(false);
        let bytes = read_pipe(&b"123456789"[..], 5, &exceeded).unwrap();
        assert_eq!(bytes, b"12345");
        assert!(exceeded.load(Ordering::Acquire));
    }

    #[test]
    fn status_entry_count_is_bounded_without_corrupting_paths() {
        let mut bytes = b"## fixture\0".to_vec();
        for index in 0..=MAX_STATUS_ENTRIES {
            bytes.extend_from_slice(format!("?? file-{index}\0").as_bytes());
        }
        let status = parse_status(Path::new("project"), &bytes, false).unwrap();
        assert_eq!(status.entries.len(), MAX_STATUS_ENTRIES);
        assert!(status.truncated);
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
        let initialized = run_git(
            &root.0,
            &args(&["init", "--quiet", "--initial-branch=fixture", "--template="]),
        );
        if matches!(initialized, Err(GitError::Unavailable)) {
            eprintln!("Git is unavailable; skipping the synthetic repository integration fixture.");
            return;
        }
        assert!(initialized.unwrap().success);
        assert!(
            run_git(
                &root.0,
                &args(&["config", "--local", "diff.suppressBlankEmpty", "true"]),
            )
            .unwrap()
            .success
        );
        let configuration = std::fs::read(root.0.join(".git/config")).unwrap();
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
        assert_eq!(status.branch, "fixture");
        assert_eq!(status.entries.len(), 2);
        assert!(
            status
                .entries
                .iter()
                .all(|entry| entry.relative_path != Path::new("outside.txt"))
        );
        let tracked = status
            .entries
            .iter()
            .find(|entry| entry.relative_path == Path::new("a[1].txt"))
            .unwrap();
        assert!(tracked.staged() && tracked.unstaged());
        assert_eq!(
            tracked.line_stats,
            Some(GitLineStats {
                additions: 4,
                deletions: 1
            })
        );
        assert!(status.entries.iter().filter(|entry| entry.untracked).all(
            |entry| entry.line_stats
                == Some(GitLineStats {
                    additions: 1,
                    deletions: 0
                })
        ));
        let staged = file_diff(&project, &tracked.path, DiffKind::Staged).unwrap();
        assert!(staged.text.contains("+baseline"));
        let worktree = file_diff(&project, &tracked.path, DiffKind::WorkingTree).unwrap();
        assert!(worktree.text.contains("-baseline") && worktree.text.contains("+edited"));
        assert!(worktree.text.contains("\n \n context\n"));
        assert!(!worktree.text.contains("unrelated"));
        assert_eq!(std::fs::read(root.0.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(root.0.join(".git/config")).unwrap(),
            configuration
        );
    }
}
