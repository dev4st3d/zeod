use super::git_workflow::{error_card, icon_btn, sec_btn};
use super::*;
use crate::views::commit_text;

// Timeline geometry. Rows sit edge to edge so the graph line stays continuous.
const GRAPH_WIDTH: f32 = 14.0;
const NODE_SIZE: f32 = 8.0;

#[derive(Clone)]
enum HistoryRow {
    Day {
        label: SharedString,
        unpushed: usize,
    },
    Commit(usize),
}

struct PreparedCommit {
    prefix: Option<commit_text::CachedPrefix>,
    subject: commit_text::CachedSubject,
    author: SharedString,
    time: SharedString,
}

impl PreparedCommit {
    fn from_summary(commit: &workflow::CommitSummary) -> Self {
        let (prefix, subject) = commit_text::prepare_subject(commit);
        Self {
            prefix,
            subject,
            author: commit.author.clone().into(),
            time: format!("· {}", commit.time()).into(),
        }
    }
}

pub(super) struct HistoryState {
    pub(super) visible: bool,
    pub(super) anchor: Option<String>,
    pub(super) reload_after_refresh: bool,
    commits: Vec<Arc<workflow::CommitSummary>>,
    prepared: Vec<PreparedCommit>,
    tracking: Option<Arc<workflow::HistoryTracking>>,
    rows: Vec<HistoryRow>,
    selected: usize,
    more: bool,
    loading: bool,
    generation: u64,
    today: Option<i64>,
    error: Option<String>,
    scroll: gpui::ListState,
}

impl HistoryState {
    pub(super) fn new() -> Self {
        Self {
            visible: false,
            anchor: None,
            reload_after_refresh: false,
            commits: Vec::new(),
            prepared: Vec::new(),
            tracking: None,
            rows: Vec::new(),
            selected: 0,
            more: false,
            loading: false,
            generation: 0,
            today: None,
            error: None,
            scroll: gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.0)),
        }
    }

    fn day_unpushed(&self, start: usize, day: &str) -> usize {
        self.commits[start..]
            .iter()
            .take_while(|c| c.day() == day)
            .filter(|c| c.local == Some(true))
            .count()
    }

    fn sync_rows(&mut self, start: usize) {
        let old_len = self.rows.len();
        let mut day = if start == 0 {
            self.rows.clear();
            String::new()
        } else {
            if start >= self.commits.len() {
                return;
            }
            let prev = self.commits[start - 1].day().to_owned();
            if self.commits[start].day() == prev {
                let extra = self.day_unpushed(start, &prev);
                if extra > 0
                    && let Some(HistoryRow::Day { unpushed, .. }) = self
                        .rows
                        .iter_mut()
                        .rev()
                        .find(|r| matches!(r, HistoryRow::Day { .. }))
                {
                    *unpushed += extra;
                }
            }
            prev
        };
        for (i, commit) in self.commits.iter().enumerate().skip(start) {
            if commit.day() != day {
                day = commit.day().to_owned();
                let label = workflow::day_label(&day, self.today).into();
                self.rows.push(HistoryRow::Day {
                    label,
                    unpushed: self.day_unpushed(i, &day),
                });
            }
            self.rows.push(HistoryRow::Commit(i));
        }
        if start == 0 {
            let offset = self.scroll.logical_scroll_top();
            self.scroll
                .splice(0..self.scroll.item_count(), self.rows.len());
            self.scroll.scroll_to(offset);
        } else if self.rows.len() > old_len {
            self.scroll
                .splice(old_len..old_len, self.rows.len() - old_len);
        }
    }
}

fn history_review_file(
    path: PathBuf,
    position: usize,
    details: Arc<workflow::CommitDetails>,
) -> ReviewFile {
    ReviewFile {
        path,
        kind: DiffKind::WorkingTree,
        position,
        total: details.files.len(),
        marker: "",
        commit: Some(details),
    }
}

impl GitPanel {
    pub(super) fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.history.visible && self.s.repository.is_none() {
            return;
        }
        self.history.visible = !self.history.visible;
        self.s.branch_picker.open = false;
        self.s.publish_picker = false;
        self.s.diff_generation += 1;
        window.focus(&self.focus);
        if self.history.visible {
            let head = self.s.repository.as_ref().and_then(|r| r.head.clone());
            if self.history.commits.is_empty() || self.history.anchor != head {
                return self.load_history(false, cx);
            }
            if let Some(c) = self.history.commits.get(self.history.selected).cloned() {
                return self.open_history_commit((*c).clone(), 0, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn load_history(&mut self, append: bool, cx: &mut Context<Self>) {
        if append && (self.history.loading || !self.history.more) {
            return;
        }
        let Some(repo) = self.s.repository.clone() else {
            return self.refresh(cx);
        };
        let h = &mut self.history;
        h.generation += 1;
        let rev = h.generation;
        h.loading = true;
        h.error = None;
        let root = self.root.clone();
        let anchor = append.then(|| h.anchor.clone()).flatten();
        let cached = append.then(|| h.tracking.clone()).flatten();
        let skip = if append { h.commits.len() } else { 0 };
        let selected = h.commits.get(h.selected).map(|c| c.id.clone());
        spawn_bg(
            cx,
            move || workflow::history_page_cached(&root, &repo, anchor.as_deref(), skip, cached),
            move |v, res, cx| {
                let h = &mut v.history;
                if h.generation != rev {
                    return;
                }
                h.loading = false;
                match res {
                    Ok(page) => {
                        h.anchor = page.anchor;
                        h.more = page.more;
                        h.tracking = Some(page.tracking);
                        if (!append || h.today.is_none()) && page.today.is_some() {
                            h.today = page.today;
                        }
                        let prep: Vec<_> = page
                            .commits
                            .iter()
                            .map(PreparedCommit::from_summary)
                            .collect();
                        let commits: Vec<_> = page.commits.into_iter().map(Arc::new).collect();
                        if append {
                            let start = h.commits.len();
                            h.commits.extend(commits);
                            h.prepared.extend(prep);
                            h.sync_rows(start);
                        } else {
                            h.commits = commits;
                            h.prepared = prep;
                            h.selected = selected
                                .and_then(|id| h.commits.iter().position(|c| c.id == id))
                                .unwrap_or(0);
                            h.sync_rows(0);
                            if h.visible
                                && let Some(c) = h.commits.get(h.selected).cloned()
                            {
                                return v.open_history_commit((*c).clone(), 0, cx);
                            }
                        }
                    }
                    Err(err) => h.error = Some(err),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn open_history_commit(
        &mut self,
        summary: workflow::CommitSummary,
        parent: usize,
        cx: &mut Context<Self>,
    ) {
        self.s.diff_generation += 1;
        let rev = self.s.diff_generation;
        let loading = Arc::new(workflow::CommitDetails {
            summary: summary.clone(),
            parent: summary.parents.get(parent).cloned(),
            parent_index: parent,
            files: Vec::new(),
        });
        let file = history_review_file((*self.root).clone(), 0, loading);
        self.emit_diff(file.clone(), DiffContent::Loading, true, cx);
        let root = self.root.clone();
        spawn_bg(
            cx,
            move || workflow::commit_details(&root, &summary, parent).map(Arc::new),
            move |v, res, cx| {
                if v.s.diff_generation != rev {
                    return;
                }
                match res {
                    Ok(details) => v.open_history_file(details, 0, false, cx),
                    Err(err) => cx.emit(ProjectPanelEvent::OpenDiff {
                        file,
                        content: DiffContent::Error(err),
                        activate: false,
                    }),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn open_history_file(
        &mut self,
        details: Arc<workflow::CommitDetails>,
        position: usize,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        if !details.files.is_empty() && position >= details.files.len() {
            return;
        }
        let path = details
            .files
            .get(position)
            .map(|f| f.path.clone())
            .unwrap_or_else(|| (*self.root).clone());
        let file = history_review_file(path, position, details.clone());
        if details.files.is_empty() {
            self.s.diff_generation += 1;
            return self.emit_diff(file, DiffContent::Ready(String::new()), activate, cx);
        }
        let root = self.root.clone();
        self.spawn_diff_load(
            file,
            activate,
            move || {
                let diff = workflow::commit_file_diff(&root, &details, position)?;
                Ok(append_truncation(
                    diff.text,
                    diff.truncated,
                    "\nDiff truncated: some changes are not shown.\n",
                ))
            },
            cx,
        );
    }

    fn select_history(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(commit) = self.history.commits.get(index).cloned() else {
            return;
        };
        self.history.selected = index;
        if let Some(row) = self
            .history
            .rows
            .iter()
            .position(|r| matches!(r, HistoryRow::Commit(i) if *i == index))
        {
            self.history.scroll.scroll_to_reveal_item(row);
        }
        self.open_history_commit((*commit).clone(), 0, cx);
    }

    pub(super) fn history_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if let Some(target) =
            step_list(Some(self.history.selected), self.history.commits.len(), key)
        {
            if target != self.history.selected {
                self.select_history(target, cx);
            }
            return cx.stop_propagation();
        }
        match key {
            "escape" => self.toggle_history(window, cx),
            "f5" => {
                self.history.reload_after_refresh = true;
                self.refresh(cx);
            }
            "enter" => self.select_history(self.history.selected, cx),
            "b" if !self.git_busy() && !self.s.not_repository => {
                self.toggle_branch_picker();
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn history_row(&self, row: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        match &self.history.rows[row] {
            HistoryRow::Day { label, unpushed } => {
                let inner = div()
                    .row(8.0)
                    .size_full()
                    .min_w_0()
                    .px_lr(6.0, 8.0)
                    .border_1()
                    .border_color(rgba(0))
                    .child(timeline(row > 0, row > 0, None))
                    .child(
                        detail_text(label.clone())
                            .flex_shrink_0()
                            .max_w(gpui::relative(0.7))
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(section_divider())
                    .children((*unpushed > 0).then(|| {
                        div()
                            .row(4.0)
                            .detail_style()
                            .flex_shrink_0()
                            .text_color(theme::success())
                            .child(icon_svg("icons/arrow-up.svg", 10.0, theme::success()))
                            .child(format!("{unpushed} unpushed"))
                    }));
                row_wrap(32.0, chrome::COMPACT_GAP, inner).into_any_element()
            }
            HistoryRow::Commit(index) => {
                let index = *index;
                let commit = &self.history.commits[index];
                let prepared = &self.history.prepared[index];
                let selected = self.history.selected == index;
                let (head, upstream) = commit_refs(commit, self.s.repository.as_ref());
                let tip_commit = Arc::clone(commit);
                let has_below = index + 1 < self.history.commits.len() || self.history.more;
                let inner = list_row_surface(
                    ("git-history-commit", index),
                    selected,
                    focused,
                    6.0,
                    8.0,
                    8.0,
                )
                .debug_selector(move || format!("git-history-commit-{index}"))
                .when(selected, |r| r.bg(theme::selection()))
                .tooltip(lazy_tooltip(move || {
                    let mut tip = format!(
                        "{}\n{} · {}\n{}",
                        tip_commit.subject, tip_commit.author, tip_commit.date, tip_commit.id
                    );
                    if tip_commit.local == Some(true) {
                        tip.push_str("\nNot pushed yet");
                    }
                    tip.into()
                }))
                .on_act(true, cx, move |v, w, cx| {
                    w.focus(&v.focus);
                    v.select_history(index, cx);
                })
                .child(timeline(index > 0, has_below, Some(commit.as_ref())))
                .child(
                    div()
                        .col(4.0)
                        .flex_min()
                        .child(
                            div()
                                .row(6.0)
                                .h(px(chrome::CHROME_LINE_HEIGHT))
                                .min_w_0()
                                .children(
                                    prepared
                                        .prefix
                                        .as_ref()
                                        .map(commit_text::cached_prefix_badge),
                                )
                                .child(
                                    div()
                                        .flex_min()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .line_height(px(chrome::CHROME_LINE_HEIGHT))
                                        .text_color(theme::bone())
                                        .when(selected, |l| l.font_weight(FontWeight::MEDIUM))
                                        .child(commit_text::cached_subject(&prepared.subject)),
                                ),
                        )
                        .child(
                            div()
                                .row(6.0)
                                .detail_style()
                                .h(px(chrome::DETAIL_LINE_HEIGHT))
                                .min_w_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w(gpui::relative(0.5))
                                        .truncate()
                                        .child(prepared.author.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .ml(px(-3.0))
                                        .child(prepared.time.clone()),
                                )
                                .child(div().flex_1())
                                .children(head.map(|(name, b)| ref_chip(name, b, true)))
                                .children(upstream.map(|u| ref_chip(u, true, false))),
                        ),
                );
                row_wrap(52.0, chrome::COMPACT_GAP, inner).into_any_element()
            }
        }
    }

    pub(super) fn render_history_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let loading = self.history.loading;
        let count = self.history.commits.len();
        div()
            .pane()
            .children((count == 0).then(|| {
                message(if loading {
                    "Loading history…"
                } else if self.history.error.is_some() {
                    "History is unavailable."
                } else {
                    "No commits yet"
                })
            }))
            .child(
                gpui::list(
                    self.history.scroll.clone(),
                    cx.processor(|v, i, w, cx| v.history_row(i, v.focus.is_focused(w), cx)),
                )
                .flex_1()
                .min_h_0()
                .min_w_0()
                .pb(px(4.0)),
            )
            .children(self.history.error.clone().map(|err| {
                error_card(
                    err,
                    [sec_btn(
                        "retry-history",
                        "icons/refresh.svg",
                        "Retry history",
                        !loading,
                    )
                    .on_act(!loading, cx, |v, _, cx| v.load_history(false, cx))
                    .into_any_element()],
                )
            }))
            .children((count > 0).then(|| {
                let label = match (count, self.history.more) {
                    (1, false) => "1 commit".to_owned(),
                    (n, false) => format!("{n} commits"),
                    (n, true) => format!("Latest {n} commits"),
                };
                div()
                    .row(8.0)
                    .h(px(32.0))
                    .flex_shrink_0()
                    .px_lr(12.0, 8.0)
                    .border_t_1()
                    .border_color(theme::edge())
                    .justify_between()
                    .child(detail_text(label).min_w_0().truncate())
                    .children((self.history.more || loading).then(|| {
                        let text = if loading { "Loading…" } else { "Load older" };
                        icon_btn(
                            "load-older-commits",
                            "icons/chevron-down.svg",
                            text,
                            ButtonVariant::Quiet,
                            24.0,
                            !loading,
                        )
                        .px(px(8.0))
                        .on_act(!loading, cx, |v, _, cx| v.load_history(true, cx))
                    }))
            }))
            .into_any_element()
    }
}

fn commit_refs(
    commit: &workflow::CommitSummary,
    repo: Option<&workflow::Repository>,
) -> (Option<(String, bool)>, Option<String>) {
    let head = commit.head.then(|| {
        repo.and_then(|r| r.branch.clone())
            .map_or(("HEAD".to_owned(), false), |b| (b, true))
    });
    let upstream = commit
        .remote_tip
        .then(|| repo?.upstream.as_ref())
        .flatten()
        .map(|u| {
            let label = u.label.as_str();
            head.as_ref()
                .filter(|(_, is_branch)| *is_branch)
                .and_then(|(name, _)| label.strip_suffix(name.as_str()))
                .and_then(|r| r.strip_suffix('/'))
                .filter(|r| !r.is_empty())
                .unwrap_or(label)
                .to_owned()
        });
    (head, upstream)
}

fn timeline(above: bool, below: bool, commit: Option<&workflow::CommitSummary>) -> Div {
    let seg = || {
        div()
            .absolute()
            .left(px((GRAPH_WIDTH - 1.0) / 2.0))
            .w(px(1.0))
            .bg(theme::edge())
    };
    let col = div().w(px(GRAPH_WIDTH)).h_full().flex_shrink_0().relative();
    let Some(commit) = commit else {
        return col.children((above && below).then(|| seg().top(px(-1.0)).bottom(px(-1.0))));
    };
    // Center of the subject line: (50 - (20 + 4 + 16)) / 2 + 20 / 2 = 15.
    let top = 15.0 - NODE_SIZE / 2.0;
    let unpushed = commit.local == Some(true);
    let tone = if unpushed {
        theme::success()
    } else if commit.head {
        theme::focus()
    } else {
        theme::ash()
    };
    col.children(above.then(|| seg().top(px(-1.0)).h(px(top + 1.0))))
        .children(below.then(|| seg().top(px(top + NODE_SIZE)).bottom(px(-1.0))))
        .child(
            div()
                .absolute()
                .left(px((GRAPH_WIDTH - NODE_SIZE) / 2.0))
                .top(px(top))
                .size(px(NODE_SIZE))
                .rounded_full()
                .border_color(tone)
                .when(commit.head, |n| n.border_2())
                .when(!commit.head, |n| n.border_1())
                .when(unpushed, |n| n.bg(tone)),
        )
}

fn ref_chip(label: String, branch: bool, current: bool) -> Div {
    let tone = if current { theme::bone() } else { theme::ash() };
    div()
        .row(3.0)
        .min_w_0()
        .max_w(px(120.0))
        .h(px(chrome::DETAIL_LINE_HEIGHT))
        .px(px(5.0))
        .overflow_hidden()
        .rounded(px(4.0))
        .when(current, |c| c.bg(theme::tint(theme::focus(), 0.16)))
        .when(!current, |c| c.border_1().border_color(theme::edge()))
        .font_family(chrome::CHROME_FONT)
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(tone)
        .children(branch.then(|| icon_svg("icons/branch.svg", 10.0, tone)))
        .child(div().min_w_0().truncate().child(label))
}
