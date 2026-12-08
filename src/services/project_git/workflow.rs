//! Explicit Git writes and snapshots shared by the sidebar and review.

use super::*;
mod history;
#[cfg(test)]
mod tests;
pub(crate) use history::{
    CommitDetails, CommitPrefix, CommitSummary, commit_details, commit_file_diff, day_label,
    history_page, inline_code,
};
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const HISTORY_PAGE_SIZE: usize = 40;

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
        .map(|value| value.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| "Git returned unreadable text.".into())
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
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

fn index_snapshot(root: &Path) -> Result<Vec<u8>, String> {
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

pub(super) struct RepositoryParts {
    head: Option<String>,
    branch: Option<String>,
    remotes: Vec<String>,
    index: Vec<u8>,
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
    let mut names = Vec::new();
    let mut upstreams = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split('\0');
        let Some(name) = fields.next() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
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

pub(super) fn read_repository_parts(root: &Path) -> Result<RepositoryParts, String> {
    thread::scope(|scope| {
        let head = scope.spawn(|| optional_head(root));
        let current = scope.spawn(|| {
            run_git(root, &args(&["symbolic-ref", "--quiet", "--short", "HEAD"]))
                .map_err(|e| e.to_string())
        });
        let remotes = scope.spawn(|| {
            text(root, &args(&["remote"]))
                .map(|value| value.lines().map(str::to_owned).collect::<Vec<_>>())
        });
        let index = scope.spawn(|| index_snapshot(root));
        let head = head
            .join()
            .map_err(|_| GitError::ReadFailed.to_string())??;
        let current = current
            .join()
            .map_err(|_| GitError::ReadFailed.to_string())??;
        let branch = current
            .success
            .then(|| String::from_utf8_lossy(&current.bytes).trim().to_owned());
        let remotes = remotes
            .join()
            .map_err(|_| GitError::ReadFailed.to_string())??;
        let index = index
            .join()
            .map_err(|_| GitError::ReadFailed.to_string())??;
        Ok(RepositoryParts {
            head,
            branch,
            remotes,
            index,
        })
    })
}

pub(super) fn finish_repository(
    root: PathBuf,
    parts: RepositoryParts,
    upstreams: &mut HashMap<String, Upstream>,
) -> Result<Repository, String> {
    let upstream = parts
        .branch
        .as_deref()
        .and_then(|branch| upstreams.remove(branch));
    let (mut ahead, mut behind) = (None, None);
    if parts.head.is_some()
        && let Some(upstream) = &upstream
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
            ahead = counts.next().and_then(|value| value.parse().ok());
            behind = counts.next().and_then(|value| value.parse().ok());
        }
    }
    Ok(Repository {
        root,
        branch: parts.branch,
        head: parts.head,
        upstream,
        remotes: parts.remotes,
        ahead,
        behind,
        index: parts.index,
    })
}

pub(crate) fn repository(project: &Path) -> Result<Repository, String> {
    let project_root = fs_root(project).map_err(|e| e.to_string())?;
    let root = repository_toplevel(&project_root).map_err(|e| e.to_string())?;
    let (parts, mut upstreams) = thread::scope(|scope| {
        let parts = scope.spawn(|| read_repository_parts(&root));
        let upstreams = scope.spawn(|| branches_and_upstreams(&root));
        let parts = parts
            .join()
            .map_err(|_| GitError::ReadFailed.to_string())??;
        let (_, upstreams) = upstreams
            .join()
            .map_err(|_| GitError::ReadFailed.to_string())??;
        Ok::<_, String>((parts, upstreams))
    })?;
    finish_repository(root, parts, &mut upstreams)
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
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if diagnostic.contains("unable to auto-detect email")
        || diagnostic.contains("Author identity unknown")
    {
        return Err(
            "Set your Git user.name and user.email, then retry the commit. Your message is kept."
                .into(),
        );
    }
    if diagnostic.contains("index.lock") {
        return Err(
            "Another Git operation is using this repository. Wait for it to finish, then retry."
                .into(),
        );
    }
    Err(recovery.to_owned())
}

fn scoped_path(project: &Path, path: &Path) -> Result<PathBuf, String> {
    let root = fs_root(project).map_err(|e| e.to_string())?;
    let path = super::super::paths::without_windows_verbatim_prefix(path);
    let relative = if path.is_absolute() {
        path.strip_prefix(&root)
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
        .starts_with(&root)
    {
        return Err("Choose a file inside this project.".into());
    }
    Ok(relative.to_path_buf())
}

/// Creates an empty repository in `project`. Offered only after a status read
/// found no enclosing repository; rerunning on an existing one is harmless.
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
    let mut paths = Vec::new();
    for entry in entries {
        paths.push(scoped_path(project, &entry.path)?);
        if let Some(original) = &entry.original_path {
            paths.push(scoped_path(project, original)?);
        }
    }
    paths.sort();
    paths.dedup();
    let mut arguments = if staged {
        args(&["add", "--all"])
    } else if optional_head(project)?.is_some() {
        args(&["restore", "--staged"])
    }
    // An unborn branch has no HEAD. Remove only the selected index entries.
    else {
        args(&["rm", "--cached", "--force", "--ignore-unmatch"])
    };
    arguments.push("--".into());
    arguments.extend(paths.iter().map(|path| literal(path)));
    write(
        project,
        &arguments,
        None,
        if staged {
            "Could not stage the selected files. Refresh and retry."
        } else {
            "Could not unstage the selected files. Refresh and retry."
        },
    )
}

pub(crate) fn commit(
    project: &Path,
    expected: &Repository,
    message: &str,
) -> Result<String, String> {
    let message = message.trim();
    if message.is_empty() {
        return Err("Write a commit message first.".into());
    }
    if message.len() > 8 * 1024 {
        return Err("Keep the commit message under 8 KiB.".into());
    }
    if optional_head(&expected.root)? != expected.head
        || index_snapshot(&expected.root)? != expected.index
    {
        return Err(
            "Staged changes changed since the last refresh. Review them before committing.".into(),
        );
    }
    let scope = fs_root(project).map_err(|e| e.to_string())?;
    let status = read_status(&expected.root).map_err(|e| e.to_string())?;
    if status.truncated {
        return Err("Too many changed files to verify the commit. Commit from the repository root in a terminal.".into());
    }
    if status.entries.iter().any(|entry| entry.conflicted) {
        return Err("Resolve merge conflicts before committing.".into());
    }
    if !status.entries.iter().any(GitEntry::staged) {
        return Err("Stage at least one change before committing.".into());
    }
    if status
        .entries
        .iter()
        .any(|entry| entry.staged() && !entry.path.starts_with(&scope))
    {
        return Err("Other project folders have staged changes. Open the repository root to commit them together.".into());
    }
    write(
        &expected.root,
        &args(&["commit", "--file=-"]),
        Some(message.as_bytes().to_vec()),
        "Commit failed. Check your Git hooks or signing setup, then retry. Your message is kept.",
    )?;
    optional_head(&expected.root)?.ok_or_else(|| {
        "Git did not return the saved commit. Refresh history before retrying.".into()
    })
}

/// Commits with nothing staged: stages exactly the listed changes, then commits them.
/// A failed commit leaves them staged so the next attempt commits the same set.
pub(crate) fn commit_all(
    project: &Path,
    expected: &Repository,
    entries: &[GitEntry],
    message: &str,
) -> Result<String, String> {
    let message = message.trim();
    if message.is_empty() {
        return Err("Write a commit message first.".into());
    }
    if message.len() > 8 * 1024 {
        return Err("Keep the commit message under 8 KiB.".into());
    }
    if optional_head(&expected.root)? != expected.head
        || index_snapshot(&expected.root)? != expected.index
    {
        return Err("Changes moved since the last refresh. Review them before committing.".into());
    }
    stage(project, entries, true)?;
    commit(project, &repository(project)?, message)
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
    if !repository.remotes.iter().any(|name| name == remote) {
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
    let current = repository(&expected.root)?;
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
    if !repository.remotes.iter().any(|name| name == remote) {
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

/// Explicit, fast-forward-only pull. Diverged histories or conflicting local edits fail
/// cleanly without creating merge commits or auto-stashing.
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
    .map_err(|error| error.to_string())?;
    if output.success && !output.truncated {
        let updated = optional_head(&current.root)?;
        if updated == expected.head {
            return Ok("Already up to date.".into());
        }
        return Ok(format!("Pulled from {}.", plan.label));
    }
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if diagnostic.contains("index.lock") {
        return Err(
            "Another Git operation is using this repository. Wait for it to finish, then retry."
                .into(),
        );
    }
    if diagnostic.contains("Not possible to fast-forward")
        || diagnostic.contains("diverging branches")
    {
        return Err(
            "Cannot fast-forward: local and remote branches have diverged. Merge or rebase in a terminal."
                .into(),
        );
    }
    if diagnostic.contains("overwritten by merge")
        || diagnostic.contains("uncommitted changes")
        || diagnostic.contains("Please commit your changes")
    {
        return Err(
            "Local changes would be overwritten by pull. Commit or discard them first, then retry."
                .into(),
        );
    }
    Err("Pull did not finish. Check authentication or your connection, then retry.".into())
}

/// Paths per Git invocation, keeping command lines well under the Windows limit.
const PATH_BATCH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    index: Vec<u8>,
    contents: Vec<Option<String>>,
    head: Option<String>,
}

/// Index entries and content hashes for `files`, in order. A missing file hashes to `None`.
fn stamp(project: &Path, files: &[DiscardFile]) -> Result<FileStamp, String> {
    let mut index = Vec::new();
    let mut contents = Vec::with_capacity(files.len());
    for batch in files.chunks(PATH_BATCH) {
        let relative = batch
            .iter()
            .map(|file| scoped_path(project, &file.path))
            .collect::<Result<Vec<_>, _>>()?;
        let mut arguments = args(&["ls-files", "--stage", "-z", "--"]);
        arguments.extend(relative.iter().map(|path| literal(path)));
        index.extend(read(project, &arguments)?);
        let mut present = Vec::with_capacity(relative.len());
        let mut arguments = args(&["hash-object", "--no-filters", "--"]);
        for path in &relative {
            match std::fs::symlink_metadata(project.join(path)) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    present.push(true);
                    arguments.push(path.as_os_str().to_owned());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => present.push(false),
                _ => return Err("Discard is only available for regular files. Handle symlinks and submodules in a terminal.".into()),
            }
        }
        let hashes = if present.contains(&true) {
            text(project, &arguments)?
        } else {
            String::new()
        };
        let mut hashes = hashes.lines();
        for present in present {
            let hash = if present {
                let hash = hashes
                    .next()
                    .ok_or("Git returned an incomplete file snapshot. Refresh and retry.")?;
                Some(hash.to_owned())
            } else {
                None
            };
            contents.push(hash);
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
    snapshot: FileStamp,
}

impl DiscardPlan {
    pub(crate) fn untracked_count(&self) -> usize {
        self.files.iter().filter(|file| file.untracked).count()
    }
}

pub(crate) fn prepare_discard(project: &Path, entries: &[GitEntry]) -> Result<DiscardPlan, String> {
    if entries.is_empty() {
        return Err("Choose a changed file first.".into());
    }
    if entries.iter().any(|entry| entry.conflicted) {
        return Err("Resolve merge conflicts before discarding changes.".into());
    }
    let project = fs_root(project).map_err(|e| e.to_string())?;
    let files = entries
        .iter()
        .map(|entry| {
            Ok(DiscardFile {
                path: project.join(scoped_path(&project, &entry.path)?),
                untracked: entry.untracked,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let before = stamp(&project, &files)?;
    let current = read_status(&project).map_err(|e| e.to_string())?;
    let unstaged: HashMap<&Path, bool> = current
        .entries
        .iter()
        .filter(|candidate| candidate.unstaged() && !candidate.conflicted)
        .map(|candidate| (candidate.path.as_path(), candidate.untracked))
        .collect();
    if files
        .iter()
        .any(|file| unstaged.get(file.path.as_path()) != Some(&file.untracked))
    {
        return Err("Git state changed since the last refresh. Refresh before discarding.".into());
    }
    if stamp(&project, &files)? != before {
        return Err("Files changed while preparing the discard. Refresh and retry.".into());
    }
    Ok(DiscardPlan {
        project,
        files,
        snapshot: before,
    })
}

pub(crate) fn discard(plan: &DiscardPlan) -> Result<(), String> {
    if stamp(&plan.project, &plan.files)? != plan.snapshot {
        return Err(
            "A file or its staged version changed. Review the new changes before discarding."
                .into(),
        );
    }
    let tracked = plan
        .files
        .iter()
        .filter(|file| !file.untracked)
        .map(|file| scoped_path(&plan.project, &file.path))
        .collect::<Result<Vec<_>, _>>()?;
    for batch in tracked.chunks(PATH_BATCH) {
        let mut arguments = args(&["restore", "--worktree", "--"]);
        arguments.extend(batch.iter().map(|path| literal(path)));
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
        .filter(|file| file.untracked)
        .map(|file| file.path.clone())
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
