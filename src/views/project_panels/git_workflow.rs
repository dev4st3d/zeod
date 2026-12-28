pub(super) use super::git_history::HistoryState;
use super::*;
use project_git::ReviewAction;

const DISCLOSURE_WIDTH: f32 = 12.0;
const ROW_ACTION_SIZE: f32 = 24.0;
const ROW_ACTION_GAP: f32 = 2.0;
const ROW_ACTIONS_WIDTH: f32 = ROW_ACTION_SIZE * 2.0 + ROW_ACTION_GAP;
const NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncOp {
    Pull,
    Push,
}

impl SyncOp {
    fn busy_label(self) -> &'static str {
        if self == Self::Pull {
            "Pulling…"
        } else {
            "Pushing…"
        }
    }

    fn icon(self) -> &'static str {
        if self == Self::Pull {
            "icons/arrow-down.svg"
        } else {
            "icons/arrow-up.svg"
        }
    }
}

enum WriteAction {
    Stage(Vec<GitEntry>, bool),
    /// With nothing staged, the listed changes are staged first and committed together.
    Commit(workflow::Repository, String, Vec<GitEntry>),
    Push(workflow::PushPlan),
    Pull(workflow::PullPlan),
    Fetch(workflow::Repository, String),
    Discard(workflow::DiscardPlan),
    SwitchBranch(String),
    CreateBranch(String),
    Init,
}

impl WriteAction {
    fn label(&self) -> &'static str {
        match self {
            Self::Stage(_, true) => "Staging…",
            Self::Stage(_, false) => "Unstaging…",
            Self::Commit(..) => "Committing…",
            Self::Push(..) => "Pushing…",
            Self::Pull(..) => "Pulling…",
            Self::Fetch(..) => "Fetching…",
            Self::Discard(..) => "Discarding…",
            Self::SwitchBranch(..) => "Switching…",
            Self::CreateBranch(..) => "Creating branch…",
            Self::Init => "Initializing…",
        }
    }

    fn run(self, root: &Path) -> Result<Option<String>, String> {
        match self {
            Self::Stage(entries, staged) => workflow::stage(root, &entries, staged).map(|()| {
                Some(
                    if staged {
                        "Changes staged."
                    } else {
                        "Changes unstaged."
                    }
                    .into(),
                )
            }),
            Self::Commit(repo, msg, unstaged) => {
                let saved = if unstaged.is_empty() {
                    workflow::commit(root, &repo, &msg)
                } else {
                    workflow::commit_all(root, &repo, &unstaged, &msg)
                };
                saved.map(|id| Some(format!("Commit saved · {}", &id[..7])))
            }
            Self::Push(p) => workflow::push(&p).map(|()| Some(format!("Pushed to {}.", p.label()))),
            Self::Pull(p) => workflow::pull(&p).map(Some),
            Self::Fetch(repo, remote) => workflow::fetch(&repo, &remote)
                .map(|()| Some("Fetched. Review incoming commits before merging.".into())),
            Self::Discard(plan) => workflow::discard(&plan).map(|()| {
                let n = plan.files.len();
                Some(match (n, plan.untracked_count()) {
                    (1, 1) => "New file moved to the Recycle Bin.".into(),
                    (1, _) => "Unstaged changes discarded.".into(),
                    (_, 0) => format!("Discarded changes in {n} files."),
                    (_, _) => {
                        format!("Discarded changes in {n} files. New files are in the Recycle Bin.")
                    }
                })
            }),
            Self::SwitchBranch(b) => project_git::switch_branch(root, &b)
                .map(|()| None)
                .map_err(|e| e.to_string()),
            Self::CreateBranch(name) => project_git::create_branch(root, &name)
                .map(|()| Some(format!("Switched to new branch {name}."))),
            Self::Init => workflow::init(root).map(|()| Some("Git repository created.".into())),
        }
    }
}

impl GitPanel {
    fn set_notice(&mut self, notice: Option<String>, cx: &mut Context<Self>) {
        self.s.notice_generation = self.s.notice_generation.wrapping_add(1);
        let gen_id = self.s.notice_generation;
        self.s.notice = notice;
        self.s.notice_task = self.s.notice.is_some().then(|| {
            let timer = cx.background_executor().timer(NOTICE_TIMEOUT);
            cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |v, cx| {
                    if v.s.notice_generation == gen_id && v.s.notice.take().is_some() {
                        v.s.notice_task = None;
                        cx.notify();
                    }
                });
            })
        });
    }

    pub(super) fn git_busy(&self) -> bool {
        self.s.operation.is_some() || self.s.pending_discard.is_some()
    }

    fn ready_repo(&self) -> Option<workflow::Repository> {
        (!self.git_busy() && !self.s.loading)
            .then(|| self.s.repository.clone())
            .flatten()
    }

    fn untruncated_entries(&self, kind: DiffKind) -> Option<Vec<GitEntry>> {
        self.s
            .status
            .as_deref()
            .is_some_and(|st| !st.truncated)
            .then(|| self.review_entries(kind))
    }

    fn run_plan(
        &mut self,
        plan: Result<WriteAction, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match plan {
            Ok(action) => self.perform_git(action, window, cx),
            Err(err) => {
                self.s.operation_error = Some(err);
                cx.notify();
            }
        }
    }

    fn perform_git(&mut self, action: WriteAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy() {
            return;
        }
        let Some(terminal) = self.terminal.upgrade() else {
            return;
        };
        let allow_dirty = matches!(
            action,
            WriteAction::Push(_)
                | WriteAction::Fetch(..)
                | WriteAction::Init
                | WriteAction::CreateBranch(_)
        );
        let is_switch = matches!(action, WriteAction::SwitchBranch(_));
        let is_create = matches!(action, WriteAction::CreateBranch(_));
        if !terminal.update(cx, |t, cx| t.begin_file_change(allow_dirty, cx)) {
            if is_create {
                self.s.branch_picker.error =
                    Some("Wait for other file operations, then retry.".into());
            } else {
                self.s.operation_error = Some(
                    if is_switch {
                        "Save or close changed editor files before switching branches."
                    } else {
                        "Save changed editor files and wait for other file operations, then retry."
                    }
                    .into(),
                );
            }
            return cx.notify();
        }
        let is_commit = matches!(action, WriteAction::Commit(..));
        let changes_branch = is_switch || is_create;
        let changes_disk = matches!(
            action,
            WriteAction::Discard(_) | WriteAction::Pull(_) | WriteAction::Init
        );
        self.s.operation = Some(action.label());
        self.s.operation_error = None;
        self.set_notice(None, cx);
        self.s.publish_picker = false;
        if is_switch {
            self.s.branch_picker.open = false;
        } else if is_create {
            self.s.branch_picker.error = None;
        }
        self.s.generation += 1;
        self.s.diff_generation += 1;
        self.s.loading = false;
        self.s.refresh_pending = false;
        let root = self.root.clone();
        let work = cx
            .background_executor()
            .spawn(async move { action.run(&root) });
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = terminal.update(cx, |t, cx| t.end_file_change(cx));
            let _ = view.update_in(cx, |v, w, cx| {
                v.s.operation = None;
                match result {
                    Ok(notice) => {
                        v.set_notice(notice, cx);
                        if is_commit {
                            v.s.commit_has_text = false;
                            v.commit_input.update(cx, |i, cx| i.set_value("", w, cx));
                        }
                        if is_create {
                            v.s.branch_picker.close();
                            v.branch_input.update(cx, |i, cx| i.set_value("", w, cx));
                            w.focus(&v.focus);
                        }
                        if changes_branch {
                            cx.emit(ProjectPanelEvent::BranchChanged);
                        } else if changes_disk {
                            cx.emit(ProjectPanelEvent::WorktreeChanged);
                        }
                    }
                    Err(err) if is_create => v.s.branch_picker.error = Some(err),
                    Err(err) => v.s.operation_error = Some(err),
                }
                if !is_create || v.s.branch_picker.error.is_none() {
                    v.s.refresh_review = !changes_branch;
                    v.refresh(cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn choose_branch(
        &mut self,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_busy() || self.branch() == Some(branch.as_str()) {
            self.s.branch_picker.open = false;
            return cx.notify();
        }
        self.perform_git(WriteAction::SwitchBranch(branch), window, cx);
    }

    pub(super) fn submit_create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy() || self.s.loading || self.s.not_repository {
            return;
        }
        let name = self.branch_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.s.branch_picker.error = Some("Write a branch name first.".into());
            return cx.notify();
        }
        self.perform_git(WriteAction::CreateBranch(name), window, cx);
    }

    pub(super) fn stage_entries(
        &mut self,
        entries: Vec<GitEntry>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.perform_git(WriteAction::Stage(entries, staged), window, cx);
    }

    pub(super) fn commit_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_commit() {
            return;
        }
        let Some(repo) = self.s.repository.clone() else {
            return;
        };
        let unstaged = if self.s.status_cache.staged_count == 0 {
            self.review_entries(DiffKind::WorkingTree)
        } else {
            Vec::new()
        };
        let msg = self.commit_input.read(cx).value().to_string();
        self.perform_git(WriteAction::Commit(repo, msg, unstaged), window, cx);
    }

    fn can_commit(&self) -> bool {
        !self.git_busy()
            && !self.s.loading
            && self.s.repository.is_some()
            && self.s.commit_has_text
            && self
                .s
                .status
                .as_deref()
                .is_some_and(|st| !st.truncated && !st.entries.is_empty())
            && !self.s.status_cache.has_conflicts
    }

    fn push_current(
        &mut self,
        remote: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.ready_repo() else {
            return;
        };
        if repo.head.is_none() || repo.remotes.is_empty() || repo.ahead == Some(0) {
            return;
        }
        if repo.upstream.is_none() && remote.is_none() {
            self.s.publish_picker = !self.s.publish_picker;
            if self.s.publish_picker {
                window.focus(&self.focus);
            }
            return cx.notify();
        }
        self.run_plan(
            workflow::push_plan(&repo, remote.as_deref()).map(WriteAction::Push),
            window,
            cx,
        );
    }

    fn pull_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.ready_repo() else {
            return;
        };
        self.run_plan(
            workflow::pull_plan(&repo).map(WriteAction::Pull),
            window,
            cx,
        );
    }

    fn fetch_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.s.repository.clone() else {
            return;
        };
        let remote = repo
            .upstream
            .as_ref()
            .map(|u| u.remote.clone())
            .or_else(|| (repo.remotes.len() == 1).then(|| repo.remotes[0].clone()));
        let plan = remote
            .map(|r| WriteAction::Fetch(repo, r))
            .ok_or_else(|| "Choose a branch with an upstream remote to fetch.".into());
        self.run_plan(plan, window, cx);
    }

    pub(super) fn request_discard(
        &mut self,
        entries: Vec<GitEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_busy() || entries.is_empty() {
            return;
        }
        self.s.operation = Some("Preparing discard…");
        self.s.operation_error = None;
        self.set_notice(None, cx);
        window.focus(&self.focus);
        let root = self.root.clone();
        spawn_bg(
            cx,
            move || workflow::prepare_discard(&root, &entries),
            |v, result, cx| {
                v.s.operation = None;
                match result {
                    Ok(plan) => v.s.pending_discard = Some(plan),
                    Err(err) => v.s.operation_error = Some(err),
                }
                if v.s.refresh_pending {
                    v.refresh(cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn refresh_active_review(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.s.review_file.clone().filter(|f| f.commit.is_none()) else {
            return;
        };
        if let Some(entry) = self.entry_by_path(&file.path) {
            let kind = if (file.kind == DiffKind::Staged && entry.staged()) || !entry.unstaged() {
                DiffKind::Staged
            } else {
                DiffKind::WorkingTree
            };
            self.open_entry(entry, kind, false, cx);
        } else {
            let empty = ReviewFile {
                total: 0,
                position: 0,
                ..file
            };
            self.emit_diff(empty, DiffContent::Ready(String::new()), false, cx);
        }
    }

    pub(in crate::views) fn dispatch_review(
        &mut self,
        file: &ReviewFile,
        action: &ReviewAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(details) = &file.commit {
            match action {
                ReviewAction::Navigate(dir) => {
                    if let Some(i) = file
                        .position
                        .checked_add_signed(*dir as isize)
                        .filter(|&i| i < details.files.len())
                    {
                        self.open_history_file(details.clone(), i, false, cx);
                    }
                }
                ReviewAction::SelectFile(i) => {
                    self.open_history_file(details.clone(), *i, false, cx)
                }
                ReviewAction::SelectParent(i) => {
                    self.open_history_commit(details.summary.clone(), *i, cx)
                }
                ReviewAction::Stage | ReviewAction::Discard => {}
            }
            return;
        }
        match action {
            ReviewAction::Navigate(dir) => self.navigate_review(&file.path, file.kind, *dir, cx),
            ReviewAction::Stage | ReviewAction::Discard => {
                if let Some(e) = self.entry_by_path(&file.path) {
                    if *action == ReviewAction::Discard {
                        self.request_discard(vec![e], window, cx);
                    } else {
                        self.stage_entries(vec![e], file.kind == DiffKind::WorkingTree, window, cx);
                    }
                }
            }
            ReviewAction::SelectFile(_) | ReviewAction::SelectParent(_) => {}
        }
    }

    fn can_sync(&self, op: SyncOp) -> bool {
        !self.git_busy()
            && !self.s.loading
            && self.s.repository.as_ref().is_some_and(|r| match op {
                SyncOp::Push => r.head.is_some() && !r.remotes.is_empty() && r.ahead != Some(0),
                SyncOp::Pull => {
                    r.branch.is_some() && r.upstream.is_some() && r.behind.is_some_and(|n| n > 0)
                }
            })
    }

    fn sync_active(&self, op: SyncOp) -> bool {
        self.s.operation == Some(op.busy_label())
    }

    fn sync_button(
        &self,
        op: SyncOp,
        id: &'static str,
        variant: ButtonVariant,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.can_sync(op);
        let repo = self.s.repository.as_ref();
        let label: SharedString = if self.sync_active(op) {
            op.busy_label().into()
        } else {
            match op {
                SyncOp::Pull => repo
                    .and_then(|r| r.behind)
                    .filter(|&n| n > 0)
                    .map_or_else(|| "Pull".into(), |n| format!("Pull {n}").into()),
                SyncOp::Push if repo.is_some_and(|r| r.upstream.is_none()) => "Publish".into(),
                SyncOp::Push => repo
                    .and_then(|r| r.ahead)
                    .filter(|&n| n > 0)
                    .map_or_else(|| "Push".into(), |n| format!("Push {n}").into()),
            }
        };
        let tip: SharedString = match op {
            SyncOp::Pull => repo.and_then(|r| r.upstream.as_ref()).map_or_else(
                || "Pull from upstream".into(),
                |u| format!("Fast-forward pull from {}", u.label).into(),
            ),
            SyncOp::Push if repo.is_some_and(|r| r.remotes.is_empty()) => {
                "No Git remote configured. Add a remote before pushing.".into()
            }
            SyncOp::Push => repo.and_then(|r| r.upstream.as_ref()).map_or_else(
                || "Publish this branch to a configured Git remote".into(),
                |u| format!("Push to {}", u.label).into(),
            ),
        };
        let btn = icon_btn(id, op.icon(), label, variant, height, on)
            .tooltip(text_tooltip(tip))
            .on_act(on, cx, move |v, w, cx| match op {
                SyncOp::Pull => v.pull_current(w, cx),
                SyncOp::Push => v.push_current(None, w, cx),
            });
        if op == SyncOp::Push {
            div()
                .flex_shrink_0()
                .on_children_prepainted(cx.processor(|v, b: Vec<Bounds<Pixels>>, _, _| {
                    v.s.publish_trigger_bounds = b.first().copied();
                }))
                .child(btn)
                .into_any_element()
        } else {
            btn.into_any_element()
        }
    }

    pub(super) fn render_change_row(
        &self,
        index: usize,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = &self.s.rows[index];
        let section = row.path.as_os_str().is_empty();
        let selected = self.s.selection_visible && self.s.selected == index;
        let pl = chrome::SMALL_GAP + row.depth.saturating_sub(1) as f32 * chrome::TREE_INDENT;
        let content = list_row_surface(
            ("git-row", index),
            selected,
            focused,
            pl,
            4.0,
            chrome::SMALL_GAP,
        )
        .group("git-change-row")
        .debug_selector(move || format!("git-row-{index}"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_act(true, cx, move |v, w, cx| {
            w.focus(&v.focus);
            v.s.selection_visible = true;
            v.open_change(index, cx);
            cx.notify();
        });
        let content = if section {
            self.section_content(content, index, cx)
        } else if let Some(entry_idx) = row.entry {
            self.file_content(content, index, entry_idx, selected, cx)
        } else {
            self.folder_content(content, index)
        };
        let spaced = section && index > 0;
        let height = if section {
            32.0 + if spaced { 8.0 } else { 0.0 }
        } else {
            chrome::TREE_ROW_HEIGHT
        };
        let guide_base =
            chrome::COMPACT_GAP + 1.0 + chrome::SMALL_GAP + DISCLOSURE_WIDTH / 2.0 - 0.5;
        div()
            .h(px(height))
            .when(spaced, |r| r.pt(px(8.0)))
            .w_full()
            .min_w_0()
            .px(px(chrome::COMPACT_GAP))
            .relative()
            .children((1..row.depth).map(|d| {
                let left = guide_base + (d - 1) as f32 * chrome::TREE_INDENT;
                div()
                    .absolute()
                    .left(px(left))
                    .top_0()
                    .bottom_0()
                    .w(px(1.0))
                    .bg(theme::edge_soft())
            }))
            .child(content)
            .into_any_element()
    }

    fn section_content(
        &self,
        content: Stateful<Div>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let row = &self.s.rows[index];
        let kind = row.kind;
        let working = kind == DiffKind::WorkingTree;
        let expanded = !self.s.collapsed.contains(&(kind, PathBuf::new()));
        let available =
            !self.git_busy() && self.s.status.as_deref().is_some_and(|st| !st.truncated);
        let conflicted = self.s.status_cache.has_unstaged_conflicts;
        let discard = working.then(|| {
            let ok = available && !conflicted;
            let tip = if conflicted {
                "Resolve merge conflicts before discarding"
            } else {
                "Discard all changes"
            };
            row_btn("git-discard-all", "icons/undo.svg", tip, ok)
                .debug_selector(|| "git-discard-all".into())
                .on_row_act(ok, cx, |v, w, cx| {
                    if let Some(entries) = v.untruncated_entries(DiffKind::WorkingTree) {
                        v.request_discard(entries, w, cx);
                    }
                })
        });
        let stage_tip = if working {
            "Stage all changes"
        } else {
            "Unstage all changes"
        };
        let stage = row_btn(
            ("git-section-stage", index),
            stage_icon(kind),
            stage_tip,
            available,
        )
        .on_row_act(available, cx, move |v, w, cx| {
            if let Some(entries) = v.untruncated_entries(kind) {
                v.stage_entries(entries, working, w, cx);
            }
        });
        content
            .child(disclosure(expanded))
            .child(
                detail_text(if working { "Changes" } else { "Staged" })
                    .flex_shrink_0()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(count_label(row.count))
            .child(section_divider())
            .child(row_action_pair(discard, stage))
    }

    fn folder_content(&self, content: Stateful<Div>, index: usize) -> Stateful<Div> {
        let row = &self.s.rows[index];
        let expanded = !self.s.collapsed.contains(&(row.kind, row.path.clone()));
        let tip_path = row.path.clone();
        content
            .tooltip(lazy_tooltip(move || {
                tip_path.to_string_lossy().into_owned().into()
            }))
            .child(disclosure(expanded))
            .child(project_icon(&row.path, true, expanded))
            .child(
                div()
                    .flex_min()
                    .truncate()
                    .text_color(theme::bone_dim())
                    .child(row.label.clone()),
            )
            .children((!expanded).then(|| count_label(row.count)))
    }

    fn file_content(
        &self,
        content: Stateful<Div>,
        index: usize,
        entry_idx: usize,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(status) = self.s.status.as_ref() else {
            return content;
        };
        let Some(entry) = status.entries.get(entry_idx) else {
            return content;
        };
        let row = &self.s.rows[index];
        let kind = row.kind;
        let working = kind == DiffKind::WorkingTree;
        let marker = entry.marker(kind);
        let enabled = !self.git_busy();
        let (tip_status, tip_root) = (Arc::clone(status), Arc::clone(&self.root));
        let discard = working.then(|| {
            let tip = if entry.untracked {
                "Discard new file · move to Recycle Bin"
            } else {
                "Discard unstaged changes"
            };
            let ok = enabled && !entry.conflicted;
            row_btn(("git-discard", index), "icons/undo.svg", tip, ok).on_row_act(
                ok,
                cx,
                move |v, w, cx| {
                    if let Some(e) = v.entry_at(entry_idx) {
                        v.request_discard(vec![e], w, cx);
                    }
                },
            )
        });
        let stage_tip = if working { "Stage" } else { "Unstage" };
        let stage = row_btn(("git-stage", index), stage_icon(kind), stage_tip, enabled).on_row_act(
            enabled,
            cx,
            move |v, w, cx| {
                if let Some(e) = v.entry_at(entry_idx) {
                    v.stage_entries(vec![e], working, w, cx);
                }
            },
        );
        content
            .tooltip(lazy_tooltip(move || {
                let Some(e) = tip_status.entries.get(entry_idx) else {
                    return SharedString::default();
                };
                let mut tip = format!("{} · {}", e.relative_path.display(), marker_meta(marker).1);
                if let Some(orig) = e.original_path.as_ref().filter(|_| marker == "R") {
                    let rel = orig.strip_prefix(&*tip_root).unwrap_or(orig);
                    tip.push_str(&format!(" from {}", rel.display()));
                }
                tip.into()
            }))
            .child(div().w(px(DISCLOSURE_WIDTH)).flex_shrink_0())
            .child(project_icon(&row.path, false, false))
            .child(
                div()
                    .flex_min()
                    .flex()
                    .text_color(marker_meta(marker).0)
                    .when(marker == "D", |n| n.line_through())
                    .child(filename(&row.path)),
            )
            .child(
                div()
                    .row(0.0)
                    .relative()
                    .flex_shrink_0()
                    .min_w(px(ROW_ACTIONS_WIDTH))
                    .h_full()
                    .justify_end()
                    .child(
                        line_counts(entry.stats(kind), entry.conflicted)
                            .when(selected, |c| c.invisible())
                            .group_hover("git-change-row", |s| s.invisible()),
                    )
                    .child(
                        row_action_pair(discard, stage)
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .when(!selected, |a| a.invisible())
                            .group_hover("git-change-row", |s| s.visible()),
                    ),
            )
    }

    fn has_expanded_folder(&self) -> bool {
        self.s
            .rows
            .windows(2)
            .any(|p| p[0].entry.is_none() && p[0].depth > 0 && p[1].depth > p[0].depth)
    }

    fn branch_select(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = !self.git_busy() && !self.s.loading && !self.s.not_repository;
        let branch: SharedString = self.branch().unwrap_or("No repository").to_owned().into();
        let open = self.s.branch_picker.open;
        let (tip_branch, not_repo) = (branch.clone(), self.s.not_repository);
        div()
            .relative()
            .min_w_0()
            .flex()
            .on_children_prepainted(cx.processor(|v, bounds: Vec<Bounds<Pixels>>, _, _| {
                v.s.branch_picker.bounds = bounds.first().copied();
            }))
            .child(
                div()
                    .id("choose-branch")
                    .row(6.0)
                    .h(px(28.0))
                    .min_w_0()
                    .px(px(6.0))
                    .box_border(
                        4.0,
                        if open { theme::edge_hard() } else { rgba(0) },
                        if open { theme::selection() } else { rgba(0) },
                    )
                    .when(on, |c| {
                        c.tab_index(0)
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if open {
                                    theme::selection()
                                } else {
                                    theme::panel_hover()
                                })
                            })
                            .active(|s| s.bg(theme::selection()))
                            .focus_visible(|s| s.border_color(theme::focus()))
                    })
                    .tooltip(lazy_tooltip(move || {
                        if not_repo {
                            "No Git repository".into()
                        } else {
                            format!("Switch branch · B\n{tip_branch}").into()
                        }
                    }))
                    .on_act(on, cx, |v, w, cx| {
                        if !v.git_busy() && !v.s.loading && !v.s.not_repository {
                            v.toggle_branch_picker();
                            w.focus(&v.focus);
                            cx.notify();
                        }
                    })
                    .child(panel_icon("icons/branch.svg"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::mono())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(12.0))
                            .line_height(px(20.0))
                            .child(branch),
                    )
                    .child(icon_svg(
                        if open {
                            "icons/chevron-up.svg"
                        } else {
                            "icons/chevron-down.svg"
                        },
                        12.0,
                        theme::ash(),
                    )),
            )
            .children(open.then(|| {
                div()
                    .absolute()
                    .top(px(28.0 + chrome::MENU_GAP))
                    .left_0()
                    .child(
                        deferred(anchored().snap_to_window().child(self.branch_menu(cx)))
                            .with_priority(1),
                    )
            }))
            .into_any_element()
    }

    fn sync_status(&self) -> Option<AnyElement> {
        let repo = self.s.repository.as_ref()?;
        let upstream = repo.upstream.as_ref()?;
        let (ahead, behind) = (repo.ahead.unwrap_or(0), repo.behind.unwrap_or(0));
        if ahead == 0 && behind == 0 {
            return None;
        }
        let label = upstream.label.clone();
        Some(
            div()
                .id("git-sync")
                .row(6.0)
                .detail_style()
                .font_family(theme::mono())
                .flex_shrink_0()
                .px(px(4.0))
                .tooltip(lazy_tooltip(move || match (ahead, behind) {
                    (a, 0) => format!("{a} commit{} to push to {label}", plural(a)).into(),
                    (0, b) => format!("{b} commit{} to pull from {label}", plural(b)).into(),
                    (a, b) => format!("{a} to push · {b} to pull · {label}").into(),
                }))
                .children((ahead > 0).then(|| {
                    div()
                        .text_color(theme::success())
                        .child(format!("↑{ahead}"))
                }))
                .children(
                    (behind > 0)
                        .then(|| div().text_color(theme::focus()).child(format!("↓{behind}"))),
                )
                .into_any_element(),
        )
    }

    fn branch_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = !self.git_busy() && !self.s.loading;
        let width = self
            .s
            .branch_picker
            .bounds
            .map_or(chrome::MENU_WIDTH, |b| f32::from(b.size.width))
            .max(chrome::MENU_WIDTH);
        controls::popup_shell(width)
            .id("branch-list")
            .track_scroll(&self.s.branch_picker.scroll)
            .occlude()
            .max_h(px(chrome::MENU_MAX_HEIGHT))
            .overflow_y_scroll()
            .font_family(chrome::CHROME_FONT)
            .text_color(theme::bone())
            .border_color(theme::edge_hard())
            .on_mouse_down_out(cx.listener(|v, e: &MouseDownEvent, _, cx| {
                if v.s
                    .branch_picker
                    .bounds
                    .is_none_or(|b| !b.contains(&e.position))
                {
                    v.s.branch_picker.close();
                    cx.notify();
                }
            }))
            .child(
                detail_text("Switch branch")
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(2.0)),
            )
            .children(self.s.branches.iter().enumerate().map(|(i, name)| {
                let chosen = name.clone();
                let current = self.branch() == Some(name.as_str());
                branch_option_row(("branch-option", i), i == self.s.branch_picker.selected, on)
                    .font_family(theme::mono())
                    .text_color(if current {
                        theme::bone()
                    } else {
                        theme::bone_dim()
                    })
                    .on_act(on, cx, move |v, w, cx| {
                        w.focus(&v.focus);
                        v.choose_branch(chosen.clone(), w, cx);
                    })
                    .child(div().flex_min().truncate().child(name.clone()))
                    .children(current.then(check_mark))
            }))
            .children(self.s.branches.is_empty().then(|| {
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(theme::ash())
                    .child("No local branches yet.")
            }))
            .children((!self.s.not_repository).then(|| self.branch_create_section(on, cx)))
    }

    fn branch_create_section(&self, on: bool, cx: &mut Context<Self>) -> Div {
        let footer = div()
            .mt(px(4.0))
            .pt(px(4.0))
            .border_t_1()
            .border_color(theme::edge());
        if !self.s.branch_picker.creating {
            let hi = self.s.branch_picker.selected == self.s.branches.len();
            return footer.child(
                branch_option_row("branch-new", hi, on)
                    .on_act(on, cx, Self::begin_create_branch)
                    .child(panel_icon("icons/plus.svg"))
                    .child("New branch…"),
            );
        }
        let busy = self.git_busy();
        footer.child(
            div()
                .col(6.0)
                .p(px(4.0))
                .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                    if e.keystroke.key == "escape" {
                        v.cancel_create_branch(w, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .row(6.0)
                        .child(
                            div().flex_min().child(
                                Input::new(&self.branch_input)
                                    .h(px(28.0))
                                    .font_family(theme::mono())
                                    .text_size(px(12.0))
                                    .disabled(busy),
                            ),
                        )
                        .child(
                            controls::button(
                                "branch-create-submit",
                                if busy { "…" } else { "Create" },
                                ButtonVariant::Secondary,
                                28.0,
                                8.0,
                                !busy,
                            )
                            .on_act(
                                !busy,
                                cx,
                                Self::submit_create_branch,
                            ),
                        ),
                )
                .children(
                    self.s
                        .branch_picker
                        .error
                        .clone()
                        .map(|err| detail_text(err).px(px(4.0)).text_color(theme::error())),
                ),
        )
    }

    fn operation_feedback(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.git_busy();
        div()
            .col(0.0)
            .flex_shrink_0()
            .min_w_0()
            .children(self.s.pending_discard.as_ref().map(|plan| {
                let (title, subject, detail, confirm) = discard_copy(plan, &self.root);
                div()
                    .id("git-pending-discard")
                    .col(8.0)
                    .p(px(12.0))
                    .border_t_1()
                    .border_color(theme::edge())
                    .bg(theme::chrome())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                        v.s.pending_discard = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.0))
                            .child(subject),
                    )
                    .child(detail_text(detail))
                    .child(
                        wrap_row(6.0)
                            .child(
                                controls::action_button("cancel-git-discard", "Cancel", true)
                                    .on_act(true, cx, |v, w, cx| {
                                        v.s.pending_discard = None;
                                        w.focus(&v.focus);
                                        cx.notify();
                                    }),
                            )
                            .child(
                                icon_btn(
                                    "confirm-git-discard",
                                    "icons/undo.svg",
                                    confirm,
                                    ButtonVariant::Danger,
                                    32.0,
                                    true,
                                )
                                .on_act(true, cx, |v, w, cx| {
                                    if let Some(plan) = v.s.pending_discard.take() {
                                        v.perform_git(WriteAction::Discard(plan), w, cx);
                                    }
                                }),
                            ),
                    )
            }))
            .children(self.s.operation_error.clone().map(|err| {
                let fetch_ok = !busy && self.s.repository.is_some();
                error_card(
                    err,
                    [
                        sec_btn("git-error-refresh", "icons/refresh.svg", "Refresh", !busy)
                            .on_act(!busy, cx, |v, _, cx| v.refresh(cx))
                            .into_any_element(),
                        sec_btn("git-error-fetch", "icons/refresh.svg", "Fetch", fetch_ok)
                            .on_act(fetch_ok, cx, Self::fetch_current)
                            .into_any_element(),
                        controls::action_button("dismiss-git-error", "Dismiss", !busy)
                            .on_act(!busy, cx, |v, _, cx| {
                                v.s.operation_error = None;
                                cx.notify();
                            })
                            .into_any_element(),
                    ],
                )
            }))
            .children(
                self.s
                    .notice
                    .as_ref()
                    .filter(|_| self.s.operation_error.is_none())
                    .map(|n| {
                        div()
                            .id("git-notice")
                            .row(6.0)
                            .px_lr(12.0, 8.0)
                            .py(px(4.0))
                            .child(
                                detail_text(n.clone())
                                    .flex_min()
                                    .whitespace_normal()
                                    .text_color(theme::success()),
                            )
                            .child(
                                icon_button(
                                    "dismiss-git-notice",
                                    "icons/close.svg",
                                    12.0,
                                    22.0,
                                    true,
                                )
                                .tooltip(text_tooltip("Dismiss"))
                                .on_act(true, cx, |v, w, cx| {
                                    v.set_notice(None, cx);
                                    w.focus(&v.focus);
                                    cx.notify();
                                }),
                            )
                    }),
            )
            .into_any_element()
    }

    fn composer(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let staged = self.s.status_cache.staged_count;
        let changes = self.change_count().unwrap_or(0);
        let can_commit = self.can_commit();
        let committing = self.s.operation == Some("Committing…");
        let show_pull = self.sync_active(SyncOp::Pull) || self.can_sync(SyncOp::Pull);
        let show_push = self.sync_active(SyncOp::Push) || self.can_sync(SyncOp::Push);
        let focused = self
            .commit_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let op = self
            .s
            .operation
            .filter(|o| !matches!(*o, "Committing…" | "Pushing…" | "Pulling…"));
        let summary = match (op, staged, changes) {
            (Some(op), _, _) => op.to_owned(),
            (None, 0, 0) => "Nothing to commit".to_owned(),
            (None, 0, 1) => "Commits 1 change".to_owned(),
            (None, 0, n) => format!("Commits all {n} changes"),
            (None, n, _) => format!("{n} staged"),
        };
        let tip = match (can_commit, staged) {
            (true, 0) => "Stage all changes and commit · Ctrl+Enter",
            (true, _) => "Commit staged changes · Ctrl+Enter",
            (false, _) => "Write a message to commit. Resolve any conflicts first.",
        };
        div()
            .p(px(12.0))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme::edge())
            .child(
                div()
                    .col(0.0)
                    .box_border(
                        6.0,
                        if focused {
                            theme::focus()
                        } else {
                            theme::edge()
                        },
                        theme::canvas(),
                    )
                    .when(!focused, |c| {
                        c.hover(|s| s.border_color(theme::edge_hard()))
                    })
                    .child(
                        Input::new(&self.commit_input)
                            .appearance(false)
                            .bordered(false)
                            .h(px(52.0))
                            .px(px(10.0))
                            .pt(px(8.0))
                            .pb_0()
                            .disabled(self.git_busy())
                            .font_family(chrome::CHROME_FONT)
                            .text_size(px(13.0)),
                    )
                    .child(
                        div()
                            .row(4.0)
                            .h(px(40.0))
                            .px_lr(10.0, 6.0)
                            .child(detail_text(summary).flex_min().truncate())
                            .children(show_pull.then(|| {
                                self.sync_button(
                                    SyncOp::Pull,
                                    "git-pull",
                                    ButtonVariant::Quiet,
                                    28.0,
                                    cx,
                                )
                            }))
                            .children(show_push.then(|| {
                                self.sync_button(
                                    SyncOp::Push,
                                    "git-push",
                                    ButtonVariant::Quiet,
                                    28.0,
                                    cx,
                                )
                            }))
                            .child(
                                icon_btn(
                                    "git-commit",
                                    "icons/check.svg",
                                    if committing {
                                        "Committing…"
                                    } else {
                                        "Commit"
                                    },
                                    ButtonVariant::Primary,
                                    28.0,
                                    can_commit,
                                )
                                .tooltip(text_tooltip(tip))
                                .on_act(
                                    can_commit,
                                    cx,
                                    Self::commit_staged,
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn init_state(&self, cx: &mut Context<Self>) -> AnyElement {
        let init = self.s.operation == Some("Initializing…");
        let ok = !self.git_busy() && !self.s.loading;
        let label = if init {
            "Initializing…"
        } else {
            "Initialize repository"
        };
        let btn = icon_btn(
            "git-init",
            "icons/plus.svg",
            label,
            ButtonVariant::Primary,
            32.0,
            ok,
        )
        .tooltip(text_tooltip("Run git init in this project folder"))
        .on_act(ok, cx, |v, w, cx| {
            if v.s.not_repository && !v.s.loading {
                v.perform_git(WriteAction::Init, w, cx);
            }
        })
        .into_any_element();
        empty_state(
            "icons/branch.svg",
            theme::ash(),
            "No Git repository",
            "Initialize one to track changes in this folder.",
            vec![btn],
        )
    }

    fn clean_state(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.s.loading {
            return controls::pane_placeholder("Reading Git status…").into_any_element();
        }
        let busy = self.git_busy();
        let repo = self.s.repository.as_ref();
        let (ahead, behind) = (
            repo.and_then(|r| r.ahead).unwrap_or(0),
            repo.and_then(|r| r.behind).unwrap_or(0),
        );
        let subtitle = match (ahead, behind) {
            _ if repo.is_some_and(|r| r.remotes.is_empty()) => "No remote configured.".to_owned(),
            _ if repo.is_some_and(|r| r.upstream.is_none()) => {
                "This branch is not published yet.".to_owned()
            }
            (0, 0) => repo
                .and_then(|r| r.upstream.as_ref())
                .map_or_else(String::new, |u| format!("In sync with {}.", u.label)),
            (a, 0) => format!("{a} commit{} to push.", plural(a)),
            (0, b) => format!("{b} commit{} to pull.", plural(b)),
            (a, b) => format!("{a} to push · {b} to pull."),
        };
        let mut actions = Vec::new();
        if let Some(repo) = repo {
            if behind > 0 || self.sync_active(SyncOp::Pull) {
                actions.push(self.sync_button(
                    SyncOp::Pull,
                    "git-clean-pull",
                    ButtonVariant::Primary,
                    32.0,
                    cx,
                ));
            }
            if repo.upstream.is_some() {
                actions.push(
                    sec_btn("git-clean-fetch", "icons/refresh.svg", "Fetch", !busy)
                        .on_act(!busy, cx, Self::fetch_current)
                        .into_any_element(),
                );
            }
        }
        empty_state(
            "icons/check.svg",
            theme::success(),
            "No changes",
            subtitle,
            actions,
        )
    }

    fn render_publish_picker(&self, busy: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let branch = self.branch().unwrap_or("branch").to_owned();
        div()
            .id("git-publish-picker")
            .col(6.0)
            .p(px(12.0))
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|v, e: &MouseDownEvent, _, cx| {
                if !v
                    .s
                    .publish_trigger_bounds
                    .is_some_and(|b| b.contains(&e.position))
                {
                    v.s.publish_picker = false;
                    cx.notify();
                }
            }))
            .child(div().text_size(px(12.0)).child("Publish branch"))
            .children(
                self.s
                    .repository
                    .as_ref()
                    .into_iter()
                    .flat_map(|r| r.remotes.iter())
                    .enumerate()
                    .map(|(i, remote)| {
                        let (r, tip_r, b) = (remote.clone(), remote.clone(), branch.clone());
                        icon_btn(
                            ("publish-remote", i),
                            "icons/arrow-up.svg",
                            r.clone(),
                            ButtonVariant::Quiet,
                            32.0,
                            !busy,
                        )
                        .w_full()
                        .justify_end()
                        .tooltip(lazy_tooltip(move || {
                            format!("Publish to {tip_r}/{b}").into()
                        }))
                        .on_act(!busy, cx, move |v, w, cx| {
                            v.push_current(Some(r.clone()), w, cx)
                        })
                    }),
            )
            .child(
                controls::action_button("cancel-publish", "Cancel", !busy).on_act(
                    !busy,
                    cx,
                    |v, w, cx| {
                        v.s.publish_picker = false;
                        w.focus(&v.focus);
                        cx.notify();
                    },
                ),
            )
    }

    pub(super) fn render_git_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.change_count().unwrap_or(0);
        let busy = self.git_busy();
        let history = self.history.visible;
        let history_ok = self.s.repository.is_some();
        let show_pull = self.can_sync(SyncOp::Pull) || self.sync_active(SyncOp::Pull);
        let body = if history {
            self.render_history_list(cx)
        } else if self.s.not_repository {
            self.init_state(cx)
        } else if count == 0 && self.s.error.is_none() {
            self.clean_state(cx)
        } else {
            div()
                .id("git-changes-area")
                .pane()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _, w, cx| {
                        v.s.selection_visible = false;
                        w.focus(&v.focus);
                        cx.notify();
                    }),
                )
                .child(
                    gpui::list(
                        self.scroll.clone(),
                        cx.processor(|v, i, w, cx| {
                            v.render_change_row(i, v.focus.is_focused(w), cx)
                        }),
                    )
                    .flex_1()
                    .min_h_0()
                    .min_w_0(),
                )
                .children(
                    self.s
                        .status
                        .as_deref()
                        .is_some_and(|st| st.truncated)
                        .then(|| message("Large change list: some entries are hidden.")),
                )
                .into_any_element()
        };
        panel_shell("git-panel", &self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .row(4.0)
                    .h(px(44.0))
                    .px(px(8.0))
                    .flex_shrink_0()
                    .children(history.then(|| {
                        hdr_btn(
                            "git-back-to-changes",
                            "icons/chevron-left.svg",
                            16.0,
                            "Back to changes",
                            true,
                        )
                        .on_row_act(true, cx, Self::toggle_history)
                    }))
                    .child(self.branch_select(cx))
                    .children((!history).then(|| self.sync_status()).flatten())
                    .child(div().flex_1())
                    .children((history && show_pull).then(|| {
                        self.sync_button(
                            SyncOp::Pull,
                            "git-pull",
                            ButtonVariant::Secondary,
                            28.0,
                            cx,
                        )
                    }))
                    .children(history.then(|| {
                        self.sync_button(
                            SyncOp::Push,
                            "git-push",
                            ButtonVariant::Secondary,
                            28.0,
                            cx,
                        )
                    }))
                    .children((!history && self.has_expanded_folder()).then(|| {
                        hdr_btn(
                            "collapse-git",
                            "icons/collapse-all.svg",
                            16.0,
                            "Collapse all folders",
                            true,
                        )
                        .on_row_act(true, cx, |v, _, cx| v.collapse_all(cx))
                    }))
                    .children((!history).then(|| {
                        hdr_btn(
                            "git-history",
                            "icons/history.svg",
                            16.0,
                            "History",
                            history_ok,
                        )
                        .on_row_act(history_ok, cx, Self::toggle_history)
                    }))
                    .child(
                        hdr_btn(
                            "refresh-git",
                            "icons/refresh.svg",
                            16.0,
                            "Refresh · F5",
                            !busy,
                        )
                        .on_row_act(!busy, cx, |v, _, cx| {
                            if v.history.visible {
                                v.history.reload_after_refresh = true;
                            }
                            v.refresh(cx);
                        }),
                    ),
            )
            .children(
                self.s
                    .publish_picker
                    .then(|| self.render_publish_picker(busy, cx)),
            )
            .child(body)
            .children(
                self.s
                    .error
                    .clone()
                    .filter(|_| !self.s.not_repository)
                    .map(|err| {
                        error_card(
                            err,
                            [
                                sec_btn("retry-git-status", "icons/refresh.svg", "Retry", !busy)
                                    .on_act(!busy, cx, |v, _, cx| v.refresh(cx))
                                    .into_any_element(),
                            ],
                        )
                    }),
            )
            .child(self.operation_feedback(cx))
            .children((!history && !self.s.not_repository).then(|| self.composer(window, cx)))
            .into_any_element()
    }
}

fn discard_copy(
    plan: &workflow::DiscardPlan,
    root: &Path,
) -> (&'static str, String, String, &'static str) {
    const KEPT: &str = "Unstaged edits will be removed. Staged content is kept.";
    match plan.files.as_slice() {
        [file] => (
            "Discard file changes?",
            file.path
                .strip_prefix(root)
                .unwrap_or(&file.path)
                .to_string_lossy()
                .into_owned(),
            if file.untracked {
                "Move this new file to the Recycle Bin."
            } else {
                KEPT
            }
            .to_owned(),
            if file.untracked {
                "Move to Recycle Bin"
            } else {
                "Discard changes"
            },
        ),
        files => (
            "Discard all changes?",
            format!("{} files", files.len()),
            match plan.untracked_count() {
                0 => KEPT.to_owned(),
                n => format!(
                    "Unstaged edits will be removed and {n} new file{} moved to the Recycle Bin. Staged content is kept.",
                    plural(n)
                ),
            },
            "Discard all",
        ),
    }
}

pub(super) fn icon_btn(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    height: f32,
    enabled: bool,
) -> Stateful<Div> {
    let color = match variant {
        ButtonVariant::Primary if enabled => theme::on_accent(),
        ButtonVariant::Danger => theme::error(),
        _ => theme::ash(),
    };
    controls::button(id, label, variant, height, 10.0, enabled)
        .flex_row_reverse()
        .child(icon_svg(icon, 14.0, color))
}

pub(super) fn sec_btn(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    on: bool,
) -> Stateful<Div> {
    icon_btn(id, icon, label, ButtonVariant::Secondary, 32.0, on)
}

fn row_btn(
    id: impl Into<ElementId>,
    icon: &'static str,
    tip: &'static str,
    on: bool,
) -> Stateful<Div> {
    icon_button(id, icon, 14.0, ROW_ACTION_SIZE, on)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(text_tooltip(tip))
}

pub(super) fn error_card(error: String, actions: impl IntoIterator<Item = AnyElement>) -> Div {
    div()
        .col(8.0)
        .p(px(12.0))
        .flex_shrink_0()
        .child(
            detail_text(error)
                .text_color(theme::error())
                .whitespace_normal(),
        )
        .child(wrap_row(6.0).children(actions))
}

fn empty_state(
    icon: &'static str,
    icon_color: Rgba,
    title: &'static str,
    subtitle: impl Into<SharedString>,
    actions: Vec<AnyElement>,
) -> AnyElement {
    let subtitle = subtitle.into();
    div()
        .col(4.0)
        .flex_1()
        .min_h_0()
        .px(px(24.0))
        .pb(px(40.0))
        .items_center()
        .justify_center()
        .text_center()
        .child(icon_svg(icon, 20.0, icon_color).mb(px(4.0)))
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
        .children((!subtitle.is_empty()).then(|| detail_text(subtitle)))
        .children((!actions.is_empty()).then(|| {
            wrap_row(6.0)
                .mt(px(12.0))
                .justify_center()
                .children(actions)
        }))
        .into_any_element()
}

fn branch_option_row(id: impl Into<ElementId>, highlighted: bool, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .row(8.0)
        .h(px(chrome::OPTION_ROW_HEIGHT))
        .w_full()
        .flex_shrink_0()
        .px(px(8.0))
        .box_border(
            4.0,
            if highlighted {
                theme::edge_hard()
            } else {
                rgba(0)
            },
            if highlighted {
                theme::selection()
            } else {
                rgba(0)
            },
        )
        .text_size(px(12.0))
        .line_height(px(20.0))
        .text_color(theme::bone())
        .when(on, |r| {
            r.cursor_pointer()
                .when(!highlighted, |r| r.hover(|s| s.bg(theme::panel_hover())))
        })
}

fn stage_icon(kind: DiffKind) -> &'static str {
    if kind == DiffKind::WorkingTree {
        "icons/plus.svg"
    } else {
        "icons/minus.svg"
    }
}

fn disclosure(expanded: bool) -> impl IntoElement {
    div()
        .row(0.0)
        .w(px(DISCLOSURE_WIDTH))
        .flex_shrink_0()
        .child(panel_icon(chevron_icon(expanded)))
}

fn count_label(count: usize) -> impl IntoElement {
    detail_text(count.to_string())
        .flex_shrink_0()
        .font_family(theme::mono())
}

fn line_counts(stats: Option<project_git::GitLineStats>, conflicted: bool) -> Div {
    div()
        .row(6.0)
        .detail_style()
        .font_family(theme::mono())
        .children(conflicted.then(|| div().text_color(theme::error()).child("Conflict")))
        .when_some(stats.filter(|_| !conflicted), |c, s| {
            c.children((s.additions > 0).then(|| {
                div()
                    .text_color(theme::success())
                    .child(format!("+{}", s.additions))
            }))
            .children((s.deletions > 0).then(|| {
                div()
                    .text_color(theme::error())
                    .child(format!("−{}", s.deletions))
            }))
        })
}

fn row_action_pair(discard: Option<Stateful<Div>>, stage: Stateful<Div>) -> Div {
    div()
        .row(ROW_ACTION_GAP)
        .flex_shrink_0()
        .child(match discard {
            Some(btn) => btn.into_any_element(),
            None => div()
                .w(px(ROW_ACTION_SIZE))
                .flex_shrink_0()
                .into_any_element(),
        })
        .child(stage)
}
