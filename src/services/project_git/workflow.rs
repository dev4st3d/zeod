//! Explicit Git writes and snapshots shared by the sidebar and review.

use super::*;
mod history;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use history::history_page;
pub(crate) use history::{
    CommitDetails, CommitPrefix, CommitSummary, HistoryTracking, commit_details, commit_file_diff,
    day_label, history_page_cached, inline_code,
};
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const HISTORY_PAGE_SIZE: usize = 40;
/// Paths per Git invocation, keeping command lines well under the Windows limit.
const PATH_BATCH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Upstream {
    pub(crate) label: String,
    pub(crate) remote: String,
    pub(crate) destination: String,
    pub(crate) tracking_ref: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Repository {
    pub(crate) root: PathBuf,
    pub(crate) branch: Option<String>,
    pub(crate) head: Option<String>,
    pub(crate) upstream: Option<Upstream>,
    pub(crate) remotes: Vec<String>,
    pub(crate) ahead: Option<usize>,
    pub(crate) behind: Option<usize>,
    pub(crate) index: Vec<u8>,
}

fn join_scope<T>(handle: thread::ScopedJoinHandle<'_, Result<T, String>>) -> Result<T, String> {
    handle
        .join()
        .map_err(|_| GitError::ReadFailed.to_string())?
}

fn read(root: &Path, arguments: &[OsString]) -> Result<Vec<u8>, String> {
    let output = checked_output(run_git(root, arguments).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if output.truncated {
        return Err(
            "Git returned too much data. Select fewer files or open a smaller project.".into(),
        );
    }
    Ok(output.bytes)
}

fn text(root: &Path, arguments: &[OsString]) -> Result<String, String> {
    String::from_utf8(read(root, arguments)?)
        .map(|v| v.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| "Git returned unreadable text.".into())
}

fn optional_head(root: &Path) -> Result<Option<String>, String> {
    let output =
        run_git(root, &args(&["rev-parse", "--verify", "HEAD"])).map_err(|e| e.to_string())?;
    if !output.success {
        return Ok(None);
    }
    let value = String::from_utf8(output.bytes).map_err(|_| "Unreadable commit ID.")?;
    let value = value.trim();
    if !oid(value) {
        return Err("Git returned an invalid commit ID.".into());
    }
    Ok(Some(value.to_owned()))
}

fn current_branch(root: &Path) -> Result<Option<String>, String> {
    let output = run_git(root, &args(&["symbolic-ref", "--quiet", "--short", "HEAD"]))
        .map_err(|e| e.to_string())?;
    Ok(output
        .success
        .then(|| String::from_utf8_lossy(&output.bytes).trim().to_owned()))
}

pub(super) fn read_remotes(root: &Path) -> Result<Vec<String>, String> {
    text(root, &args(&["remote"])).map(|v| v.lines().map(str::to_owned).collect())
}

pub(super) fn index_snapshot(root: &Path) -> Result<Vec<u8>, String> {
    read(
        root,
        &args(&[
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-renames",
            "--abbrev=64",
            "--no-ext-diff",
            "--no-textconv",
        ]),
    )
}

pub(super) fn branches_and_upstreams(
    root: &Path,
) -> Result<(Vec<String>, HashMap<String, Upstream>), String> {
    let output = read(
        root,
        &args(&[
            "for-each-ref",
            "--format=%(refname:short)%00%(upstream:short)%00%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream)",
            "refs/heads/",
        ]),
    )?;
    let text = String::from_utf8(output).map_err(|_| "Git returned unreadable text.".to_owned())?;
    let (mut names, mut upstreams) = (Vec::new(), HashMap::new());
    for line in text.lines() {
        let mut fields = line.split('\0');
        let Some(name) = fields.next().filter(|n| !n.is_empty()) else {
            continue;
        };
        names.push(name.to_owned());
        if let (Some(label), Some(remote), Some(destination), Some(tracking_ref)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
            && !label.is_empty()
            && !remote.is_empty()
        {
            upstreams.insert(
                name.to_owned(),
                Upstream {
                    label: label.into(),
                    remote: remote.into(),
                    destination: destination.into(),
                    tracking_ref: tracking_ref.into(),
                },
            );
        }
    }
    Ok((names, upstreams))
}

/// Lightweight ref-only repository identity (no `index_snapshot` or `rev-list` spawns).
fn read_branch_state(root: &Path) -> Result<Repository, String> {
    let (head, branch, remotes, (_, mut upstreams)) = thread::scope(|scope| {
        let head = scope.spawn(|| optional_head(root));
        let branch = scope.spawn(|| current_branch(root));
        let remotes = scope.spawn(|| read_remotes(root));
        let upstreams = scope.spawn(|| branches_and_upstreams(root));
        Ok::<_, String>((
            join_scope(head)?,
            join_scope(branch)?,
            join_scope(remotes)?,
            join_scope(upstreams)?,
        ))
    })?;
    let upstream = branch.as_deref().and_then(|name| upstreams.remove(name));
    Ok(Repository {
        root: root.to_path_buf(),
        branch,
        head,
        upstream,
        remotes,
        ahead: None,
        behind: None,
        index: Vec::new(),
    })
}

#[cfg(test)]
pub(crate) fn repository(project: &Path) -> Result<Repository, String> {
    let project_root = fs_root(project).map_err(|e| e.to_string())?;
    let root = repository_toplevel(&project_root).map_err(|e| e.to_string())?;
    let (mut repo, index) = thread::scope(|scope| {
        let state = scope.spawn(|| read_branch_state(&root));
        let index = scope.spawn(|| index_snapshot(&root));
        Ok::<_, String>((join_scope(state)?, join_scope(index)?))
    })?;
    repo.index = index;
    if repo.head.is_some()
        && let Some(upstream) = &repo.upstream
    {
        let output = run_git(
            &root,
            &args(&[
                "rev-list",
                "--left-right",
                "--count",
                &format!("HEAD...{}", upstream.tracking_ref),
                "--",
            ]),
        )
        .map_err(|e| e.to_string())?;
        if output.success {
            let counts = String::from_utf8_lossy(&output.bytes);
            let mut counts = counts.split_whitespace();
            repo.ahead = counts.next().and_then(|v| v.parse().ok());
            repo.behind = counts.next().and_then(|v| v.parse().ok());
        }
    }
    Ok(repo)
}

fn classify_write_stderr(stderr: &[u8]) -> Option<&'static str> {
    let diagnostic = String::from_utf8_lossy(stderr);
    if diagnostic.contains("index.lock") {
        Some("Another Git operation is using this repository. Wait for it to finish, then retry.")
    } else if diagnostic.contains("unable to auto-detect email")
        || diagnostic.contains("Author identity unknown")
    {
        Some("Set your Git user.name and user.email, then retry the commit. Your message is kept.")
    } else {
        None
    }
}

fn write(
    root: &Path,
    arguments: &[OsString],
    input: Option<Vec<u8>>,
    recovery: &str,
) -> Result<(), String> {
    let output =
        run_git_with_input(root, arguments, input, WRITE_TIMEOUT).map_err(|e| e.to_string())?;
    if output.success && !output.truncated {
        return Ok(());
    }
    Err(classify_write_stderr(&output.stderr)
        .unwrap_or(recovery)
        .to_owned())
}

fn scoped_path_in(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let path = super::super::paths::without_windows_verbatim_prefix(path);
    let relative = if path.is_absolute() {
        path.strip_prefix(root)
            .map_err(|_| "Choose a file inside this project.")?
    } else {
        &path
    };
    relative_path(relative).map_err(|e| e.to_string())?;
    // A final symlink is a Git entry; ancestor symlinks may not escape the project.
    let mut ancestor = root
        .join(relative)
        .parent()
        .map(Path::to_path_buf)
        .ok_or("Invalid file path.")?;
    while !ancestor.exists() {
        if !ancestor.pop() {
            return Err("The file's folder is unavailable.".into());
        }
    }
    if !fs_root(&ancestor)
        .map_err(|e| e.to_string())?
        .starts_with(root)
    {
        return Err("Choose a file inside this project.".into());
    }
    Ok(relative.to_path_buf())
}

/// Creates an empty repository in `project`.
pub(crate) fn init(project: &Path) -> Result<(), String> {
    write(
        project,
        &args(&["init", "--quiet"]),
        None,
        "Could not create a Git repository. Check the folder's permissions, then retry.",
    )
}

pub(crate) fn stage(project: &Path, entries: &[GitEntry], staged: bool) -> Result<(), String> {
    if entries.is_empty() {
        return Err("Choose a changed file first.".into());
    }
    let root = fs_root(project).map_err(|e| e.to_string())?;
    let mut paths = Vec::with_capacity(entries.len());
    for entry in entries {
        paths.push(scoped_path_in(&root, &entry.path)?);
        if let Some(original) = &entry.original_path {
            paths.push(scoped_path_in(&root, original)?);
        }
    }
    paths.sort();
    paths.dedup();
    let mut arguments = if staged {
        args(&["add", "--all"])
    } else if optional_head(&root)?.is_some() {
        args(&["restore", "--staged"])
    } else {
        // An unborn branch has no HEAD. Remove only the selected index entries.
        args(&["rm", "--cached", "--force", "--ignore-unmatch"])
    };
    arguments.push("--".into());
    arguments.extend(paths.iter().map(|p| literal(p)));
    write(
        &root,
        &arguments,
        None,
        if staged {
            "Could not stage the selected files. Refresh and retry."
        } else {
            "Could not unstage the selected files. Refresh and retry."
        },
    )
}

fn validate_commit_message(message: &str) -> Result<&str, String> {
    let message = message.trim();
    if message.is_empty() {
        Err("Write a commit message first.".into())
    } else if message.len() > 8 * 1024 {
        Err("Keep the commit message under 8 KiB.".into())
    } else {
        Ok(message)
    }
}

fn verify_index_unchanged(expected: &Repository, stale: &str) -> Result<(), String> {
    let (head, index) = thread::scope(|scope| {
        let head = scope.spawn(|| optional_head(&expected.root));
        let index = scope.spawn(|| index_snapshot(&expected.root));
        Ok::<_, String>((join_scope(head)?, join_scope(index)?))
    })?;
    if head != expected.head || index != expected.index {
        return Err(stale.into());
    }
    Ok(())
}

fn commit_verified(project: &Path, repo_root: &Path, message: &str) -> Result<String, String> {
    let scope = fs_root(project).map_err(|e| e.to_string())?;
    let status = read_status_light_in(repo_root, repo_root).map_err(|e| e.to_string())?;
    if status.truncated {
        return Err("Too many changed files to verify the commit. Commit from the repository root in a terminal.".into());
    }
    if status.entries.iter().any(|e| e.conflicted) {
        return Err("Resolve merge conflicts before committing.".into());
    }
    if !status.entries.iter().any(GitEntry::staged) {
        return Err("Stage at least one change before committing.".into());
    }
    if status
        .entries
        .iter()
        .any(|e| e.staged() && !e.path.starts_with(&scope))
    {
        return Err("Other project folders have staged changes. Open the repository root to commit them together.".into());
    }
    write(
        repo_root,
        &args(&["commit", "--file=-"]),
        Some(message.as_bytes().to_vec()),
        "Commit failed. Check your Git hooks or signing setup, then retry. Your message is kept.",
    )?;
    optional_head(repo_root)?.ok_or_else(|| {
        "Git did not return the saved commit. Refresh history before retrying.".into()
    })
}

pub(crate) fn commit(
    project: &Path,
    expected: &Repository,
    message: &str,
) -> Result<String, String> {
    let message = validate_commit_message(message)?;
    verify_index_unchanged(
        expected,
        "Staged changes changed since the last refresh. Review them before committing.",
    )?;
    commit_verified(project, &expected.root, message)
}

/// Commits with nothing staged: stages the listed changes, then commits them directly.
pub(crate) fn commit_all(
    project: &Path,
    expected: &Repository,
    entries: &[GitEntry],
    message: &str,
) -> Result<String, String> {
    let message = validate_commit_message(message)?;
    verify_index_unchanged(
        expected,
        "Changes moved since the last refresh. Review them before committing.",
    )?;
    stage(project, entries, true)?;
    commit_verified(project, &expected.root, message)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PushPlan {
    pub(crate) repository: Repository,
    pub(crate) remote: String,
    pub(crate) destination: String,
    pub(crate) publish: bool,
}

impl PushPlan {
    pub(crate) fn label(&self) -> String {
        format!(
            "{}/{}",
            self.remote,
            self.destination
                .strip_prefix("refs/heads/")
                .unwrap_or(&self.destination)
        )
    }
}

pub(crate) fn push_plan(repository: &Repository, remote: Option<&str>) -> Result<PushPlan, String> {
    let branch = repository
        .branch
        .as_deref()
        .ok_or("Create or switch to a branch before pushing.")?;
    if repository.head.is_none() {
        return Err("Create a commit before publishing this branch.".into());
    }
    if let Some(upstream) = &repository.upstream {
        if !repository.remotes.contains(&upstream.remote) {
            return Err(
                "The upstream remote is unavailable. Check your Git remote configuration.".into(),
            );
        }
        return Ok(PushPlan {
            repository: repository.clone(),
            remote: upstream.remote.clone(),
            destination: upstream.destination.clone(),
            publish: false,
        });
    }
    let remote = remote.ok_or("Choose a remote to publish this branch.")?;
    if !repository.remotes.iter().any(|n| n == remote) {
        return Err("Choose an available Git remote.".into());
    }
    Ok(PushPlan {
        repository: repository.clone(),
        remote: remote.into(),
        destination: format!("refs/heads/{branch}"),
        publish: true,
    })
}

fn verify_branch_unchanged(expected: &Repository, error: &str) -> Result<Repository, String> {
    let current = read_branch_state(&expected.root)?;
    if current.head != expected.head
        || current.branch != expected.branch
        || current.upstream != expected.upstream
    {
        return Err(error.into());
    }
    Ok(current)
}

pub(crate) fn push(plan: &PushPlan) -> Result<(), String> {
    let current = verify_branch_unchanged(
        &plan.repository,
        "The branch changed. Refresh and review the outgoing commits before pushing.",
    )?;
    if !current.remotes.contains(&plan.remote) || !plan.destination.starts_with("refs/heads/") {
        return Err("The push destination is no longer available. Refresh and retry.".into());
    }
    let head = current.head.as_deref().ok_or("Create a commit first.")?;
    if !run_git(
        &current.root,
        &args(&["check-ref-format", &plan.destination]),
    )
    .map_err(|e| e.to_string())?
    .success
    {
        return Err("Choose a valid remote branch.".into());
    }
    // Pin the source object so an external commit cannot silently expand this push.
    write(
        &current.root,
        &args(&[
            "push",
            "--porcelain",
            "--no-force",
            "--no-mirror",
            "--no-follow-tags",
            "--no-prune",
            "--",
            &plan.remote,
            &format!("{head}:{}", plan.destination),
        ]),
        None,
        "Push did not finish. Your commits are saved locally. Check authentication or your connection; if the remote changed, fetch and review before retrying.",
    )?;
    if plan.publish {
        let branch = current
            .branch
            .as_deref()
            .ok_or("The branch is no longer available.")?;
        write(
            &current.root,
            &args(&[
                "branch",
                &format!("--set-upstream-to={}", plan.label()),
                "--",
                branch,
            ]),
            None,
            "The push succeeded, but upstream tracking could not be saved. Set the branch upstream before pushing again.",
        )?;
    }
    Ok(())
}

pub(crate) fn fetch(repository: &Repository, remote: &str) -> Result<(), String> {
    if !repository.remotes.iter().any(|n| n == remote) {
        return Err("Choose an available Git remote.".into());
    }
    write(
        &repository.root,
        &args(&["fetch", "--no-recurse-submodules", "--", remote]),
        None,
        "Fetch failed. Check authentication and your connection, then retry.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullPlan {
    pub(crate) repository: Repository,
    pub(crate) remote: String,
    pub(crate) label: String,
}

pub(crate) fn pull_plan(repository: &Repository) -> Result<PullPlan, String> {
    if repository.branch.is_none() {
        return Err("Switch to a branch before pulling.".into());
    }
    let upstream = repository
        .upstream
        .as_ref()
        .ok_or("This branch has no upstream to pull from.")?;
    if !repository.remotes.contains(&upstream.remote) {
        return Err(
            "The upstream remote is unavailable. Check your Git remote configuration.".into(),
        );
    }
    Ok(PullPlan {
        repository: repository.clone(),
        remote: upstream.remote.clone(),
        label: upstream.label.clone(),
    })
}

/// Explicit, fast-forward-only pull. Diverged histories or conflicting edits fail cleanly.
pub(crate) fn pull(plan: &PullPlan) -> Result<String, String> {
    let expected = &plan.repository;
    let current = verify_branch_unchanged(
        expected,
        "The branch changed. Refresh and review incoming commits before pulling.",
    )?;
    if !current.remotes.contains(&plan.remote) {
        return Err("The upstream remote is no longer available. Refresh and retry.".into());
    }
    let output = run_git_with_input(
        &current.root,
        &args(&[
            "pull",
            "--ff-only",
            "--no-rebase",
            "--no-recurse-submodules",
            "--no-autostash",
            "--",
            &plan.remote,
        ]),
        None,
        WRITE_TIMEOUT,
    )
    .map_err(|e| e.to_string())?;
    if output.success && !output.truncated {
        return Ok(if optional_head(&current.root)? == expected.head {
            "Already up to date.".into()
        } else {
            format!("Pulled from {}.", plan.label)
        });
    }
    if let Some(msg) = classify_write_stderr(&output.stderr) {
        return Err(msg.into());
    }
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if diagnostic.contains("Not possible to fast-forward")
        || diagnostic.contains("diverging branches")
    {
        Err("Cannot fast-forward: local and remote branches have diverged. Merge or rebase in a terminal.".into())
    } else if diagnostic.contains("overwritten by merge")
        || diagnostic.contains("uncommitted changes")
        || diagnostic.contains("Please commit your changes")
    {
        Err(
            "Local changes would be overwritten by pull. Commit or discard them first, then retry."
                .into(),
        )
    } else {
        Err("Pull did not finish. Check authentication or your connection, then retry.".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    index: Vec<u8>,
    contents: Vec<Option<String>>,
    head: Option<String>,
}

fn stamp_in(project: &Path, relative_paths: &[PathBuf]) -> Result<FileStamp, String> {
    let mut index = Vec::new();
    let mut contents = Vec::with_capacity(relative_paths.len());
    for batch in relative_paths.chunks(PATH_BATCH) {
        let mut ls_args = args(&["ls-files", "--stage", "-z", "--"]);
        ls_args.extend(batch.iter().map(|p| literal(p)));
        let mut present = Vec::with_capacity(batch.len());
        let mut hash_args = args(&["hash-object", "--no-filters", "--"]);
        for path in batch {
            match std::fs::symlink_metadata(project.join(path)) {
                Ok(m) if m.file_type().is_file() => {
                    present.push(true);
                    hash_args.push(path.as_os_str().to_owned());
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => present.push(false),
                _ => return Err("Discard is only available for regular files. Handle symlinks and submodules in a terminal.".into()),
            }
        }
        let has_present = present.contains(&true);
        let (batch_index, hashes) = thread::scope(|scope| {
            let ls = scope.spawn(|| read(project, &ls_args));
            let hash = has_present.then(|| scope.spawn(|| text(project, &hash_args)));
            Ok::<_, String>((
                join_scope(ls)?,
                match hash {
                    Some(h) => join_scope(h)?,
                    None => String::new(),
                },
            ))
        })?;
        index.extend(batch_index);
        let mut hashes = hashes.lines();
        for exists in present {
            contents.push(if exists {
                Some(
                    hashes
                        .next()
                        .ok_or("Git returned an incomplete file snapshot. Refresh and retry.")?
                        .to_owned(),
                )
            } else {
                None
            });
        }
    }
    Ok(FileStamp {
        index,
        contents,
        head: optional_head(project)?,
    })
}

#[derive(Clone, Debug)]
pub(crate) struct DiscardFile {
    pub(crate) path: PathBuf,
    /// New files go to the Recycle Bin; tracked files are restored from the index.
    pub(crate) untracked: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct DiscardPlan {
    pub(crate) project: PathBuf,
    pub(crate) files: Vec<DiscardFile>,
    relative: Vec<PathBuf>,
    snapshot: FileStamp,
}

impl DiscardPlan {
    pub(crate) fn untracked_count(&self) -> usize {
        self.files.iter().filter(|f| f.untracked).count()
    }
}

pub(crate) fn prepare_discard(project: &Path, entries: &[GitEntry]) -> Result<DiscardPlan, String> {
    if entries.is_empty() {
        return Err("Choose a changed file first.".into());
    }
    if entries.iter().any(|e| e.conflicted) {
        return Err("Resolve merge conflicts before discarding changes.".into());
    }
    let project = fs_root(project).map_err(|e| e.to_string())?;
    let (mut relative, mut files) = (
        Vec::with_capacity(entries.len()),
        Vec::with_capacity(entries.len()),
    );
    for entry in entries {
        let rel = scoped_path_in(&project, &entry.path)?;
        files.push(DiscardFile {
            path: project.join(&rel),
            untracked: entry.untracked,
        });
        relative.push(rel);
    }
    let repo_root = repository_toplevel(&project).map_err(|e| e.to_string())?;
    let current = read_status_light_in(&project, &repo_root).map_err(|e| e.to_string())?;
    let unstaged: HashMap<&Path, bool> = current
        .entries
        .iter()
        .filter(|c| c.unstaged() && !c.conflicted)
        .map(|c| (c.path.as_path(), c.untracked))
        .collect();
    if files
        .iter()
        .any(|f| unstaged.get(f.path.as_path()) != Some(&f.untracked))
    {
        return Err("Git state changed since the last refresh. Refresh before discarding.".into());
    }
    let snapshot = stamp_in(&project, &relative)?;
    Ok(DiscardPlan {
        project,
        files,
        relative,
        snapshot,
    })
}

pub(crate) fn discard(plan: &DiscardPlan) -> Result<(), String> {
    if stamp_in(&plan.project, &plan.relative)? != plan.snapshot {
        return Err(
            "A file or its staged version changed. Review the new changes before discarding."
                .into(),
        );
    }
    let tracked: Vec<&PathBuf> = plan
        .files
        .iter()
        .zip(&plan.relative)
        .filter(|(f, _)| !f.untracked)
        .map(|(_, rel)| rel)
        .collect();
    for batch in tracked.chunks(PATH_BATCH) {
        let mut arguments = args(&["restore", "--worktree", "--"]);
        arguments.extend(batch.iter().map(|p| literal(p)));
        write(
            &plan.project,
            &arguments,
            None,
            "Could not discard unstaged changes. Refresh and retry.",
        )?;
    }
    let untracked: Vec<PathBuf> = plan
        .files
        .iter()
        .filter(|f| f.untracked)
        .map(|f| f.path.clone())
        .collect();
    if untracked.is_empty() {
        return Ok(());
    }
    let result = super::super::file_operations::run(
        &plan.project,
        super::super::file_operations::Operation::Trash(untracked),
        &AtomicBool::new(false),
    );
    result.error.map_or(Ok(()), Err)
}
