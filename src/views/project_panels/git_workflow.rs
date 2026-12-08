pub(super) use super::git_history::HistoryState;
use super::*;
use crate::views::controls::FocusVisible;
use project_git::ReviewAction;

enum WriteAction {
    Stage(Vec<GitEntry>, bool),
    /// With nothing staged, the listed changes are staged first and committed together.
    Commit(workflow::Repository, String, Vec<GitEntry>),
    Push(workflow::PushPlan),
    Pull(workflow::PullPlan),
    Fetch(workflow::Repository, String),
    Discard(workflow::DiscardPlan),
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
            Self::Init => "Initializing…",
        }
    }
    fn run(self, root: &std::path::Path) -> Result<String, String> {
        match self {
            Self::Stage(entries, staged) => workflow::stage(root, &entries, staged).map(|()| {
                if staged {
                    "Changes staged."
                } else {
                    "Changes unstaged."
                }
                .into()
            }),
            Self::Commit(repository, message, unstaged) => {
                let saved = if unstaged.is_empty() {
                    workflow::commit(root, &repository, &message)
                } else {
                    workflow::commit_all(root, &repository, &unstaged, &message)
                };
                saved.map(|id| format!("Commit saved · {}", &id[..7]))
            }
            Self::Push(plan) => {
                workflow::push(&plan).map(|()| format!("Pushed to {}.", plan.label()))
            }
            Self::Pull(plan) => workflow::pull(&plan),
            Self::Fetch(repository, remote) => workflow::fetch(&repository, &remote)
                .map(|()| "Fetched. Review incoming commits before merging.".into()),
            Self::Discard(plan) => workflow::discard(&plan).map(|()| {
                let files = plan.files.len();
                match (files, plan.untracked_count()) {
                    (1, 1) => "New file moved to the Recycle Bin.".into(),
                    (1, _) => "Unstaged changes discarded.".into(),
                    (_, 0) => format!("Discarded changes in {files} files."),
                    (_, _) => format!(
                        "Discarded changes in {files} files. New files are in the Recycle Bin."
                    ),
                }
            }),
            Self::Init => workflow::init(root).map(|()| "Git repository created.".into()),
        }
    }
}

impl GitPanel {
    pub(super) fn git_busy(&self) -> bool {
        self.operation.is_some() || self.switching || self.pending_discard.is_some()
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
            WriteAction::Push(_) | WriteAction::Fetch(..) | WriteAction::Init
        );
        if !terminal.update(cx, |terminal, cx| {
            terminal.begin_file_change(allow_dirty, cx)
        }) {
            self.operation_error = Some(
                "Save changed editor files and wait for other file operations, then retry.".into(),
            );
            cx.notify();
            return;
        }
        let is_commit = matches!(action, WriteAction::Commit(..));
        let changes_disk = matches!(
            action,
            WriteAction::Discard(_) | WriteAction::Pull(_) | WriteAction::Init
        );
        self.operation = Some(action.label());
        self.operation_error = None;
        self.notice = None;
        self.publish_picker = false;
        self.generation += 1;
        self.diff_generation += 1;
        self.loading = false;
        self.refresh_pending = false;
        let root = self.root.clone();
        let work = cx
            .background_executor()
            .spawn(async move { action.run(&root) });
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = terminal.update(cx, |terminal, cx| terminal.end_file_change(cx));
            let _ = view.update_in(cx, |view, window, cx| {
                view.operation = None;
                match result {
                    Ok(notice) => {
                        view.notice = Some(notice);
                        if is_commit {
                            view.commit_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        if changes_disk {
                            cx.emit(ProjectPanelEvent::WorktreeChanged);
                        }
                    }
                    Err(error) => view.operation_error = Some(error),
                }
                view.refresh_review = true;
                view.refresh(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn stage_entries(
        &mut self,
        entries: Vec<GitEntry>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A background refresh does not block staging: `perform_git` supersedes it
        // and refreshes again afterwards, so a click is never silently dropped.
        self.perform_git(WriteAction::Stage(entries, staged), window, cx);
    }

    fn initialize_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.not_repository || self.loading {
            return;
        }
        self.perform_git(WriteAction::Init, window, cx);
    }

    /// Commits the staged changes, or every listed change when nothing is staged.
    pub(super) fn commit_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_commit(cx) {
            return;
        }
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let unstaged = if self.staged_count() == 0 {
            self.review_entries(DiffKind::WorkingTree)
        } else {
            Vec::new()
        };
        let message = self.commit_input.read(cx).value().to_string();
        self.perform_git(
            WriteAction::Commit(repository, message, unstaged),
            window,
            cx,
        );
    }

    fn staged_count(&self) -> usize {
        self.status.as_ref().map_or(0, |status| {
            status.entries.iter().filter(|entry| entry.staged()).count()
        })
    }

    fn can_commit(&self, cx: &gpui::App) -> bool {
        !self.git_busy()
            && !self.loading
            && self.repository.is_some()
            && !self.commit_input.read(cx).value().trim().is_empty()
            && self.status.as_ref().is_some_and(|status| {
                !status.truncated
                    && !status.entries.is_empty()
                    && !status.entries.iter().any(|entry| entry.conflicted)
            })
    }

    pub(super) fn push_current(
        &mut self,
        remote: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_busy() || self.loading {
            return;
        }
        let Some(repository) = self.repository.clone() else {
            return;
        };
        if repository.head.is_none() || repository.remotes.is_empty() || repository.ahead == Some(0)
        {
            return;
        }
        if repository.upstream.is_none() && remote.is_none() {
            self.publish_picker = !self.publish_picker;
            cx.notify();
            return;
        }
        match workflow::push_plan(&repository, remote.as_deref()) {
            Ok(plan) => self.perform_git(WriteAction::Push(plan), window, cx),
            Err(error) => {
                self.operation_error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn pull_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy() || self.loading {
            return;
        }
        let Some(repository) = self.repository.clone() else {
            return;
        };
        match workflow::pull_plan(&repository) {
            Ok(plan) => self.perform_git(WriteAction::Pull(plan), window, cx),
            Err(error) => {
                self.operation_error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn fetch_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let remote = repository
            .upstream
            .as_ref()
            .map(|upstream| upstream.remote.clone())
            .or_else(|| (repository.remotes.len() == 1).then(|| repository.remotes[0].clone()));
        if let Some(remote) = remote {
            self.perform_git(WriteAction::Fetch(repository, remote), window, cx);
        } else {
            self.operation_error = Some("Choose a branch with an upstream remote to fetch.".into());
            cx.notify();
        }
    }

    /// Prepares a confirmation for discarding the unstaged changes in `entries`.
    pub(super) fn request_discard(
        &mut self,
        entries: Vec<GitEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Preparing re-reads Git state itself, so an in-flight refresh need not block it.
        if self.git_busy() || entries.is_empty() {
            return;
        }
        self.operation = Some("Preparing discard…");
        self.operation_error = None;
        self.notice = None;
        window.focus(&self.focus);
        let root = self.root.clone();
        let work = cx
            .background_executor()
            .spawn(async move { workflow::prepare_discard(&root, &entries) });
        cx.spawn(async move |view, cx| {
            let result = work.await;
            let _ = view.update(cx, |view, cx| {
                view.operation = None;
                match result {
                    Ok(plan) => view.pending_discard = Some(plan),
                    Err(error) => view.operation_error = Some(error),
                }
                if view.refresh_pending {
                    view.refresh(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(plan) = self.pending_discard.take() {
            self.perform_git(WriteAction::Discard(plan), window, cx);
        }
    }

    pub(super) fn refresh_active_review(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self
            .review_file
            .clone()
            .filter(|file| file.commit.is_none())
        else {
            return;
        };
        let entry = self
            .status
            .as_ref()
            .and_then(|status| status.entries.iter().find(|entry| entry.path == file.path))
            .cloned();
        if let Some(entry) = entry {
            let kind = if (file.kind == DiffKind::Staged && entry.staged()) || !entry.unstaged() {
                DiffKind::Staged
            } else {
                DiffKind::WorkingTree
            };
            self.open_entry(entry, kind, false, cx);
        } else {
            let file = ReviewFile {
                total: 0,
                position: 0,
                ..file
            };
            self.review_file = Some(file.clone());
            cx.emit(ProjectPanelEvent::OpenDiff {
                file,
                content: DiffContent::Ready(String::new()),
                activate: false,
            });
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
                ReviewAction::Navigate(direction) => {
                    if *direction == 0 {
                        self.open_history_file(details.clone(), file.position, false, cx);
                    } else if let Some(index) = file
                        .position
                        .checked_add_signed(*direction as isize)
                        .filter(|index| *index < details.files.len())
                    {
                        self.open_history_file(details.clone(), index, false, cx);
                    }
                }
                ReviewAction::SelectFile(index) => {
                    self.open_history_file(details.clone(), *index, false, cx)
                }
                ReviewAction::SelectParent(index) => {
                    self.open_history_commit(details.summary.clone(), *index, cx)
                }
                ReviewAction::Stage | ReviewAction::Discard => {}
            }
            return;
        }
        match action {
            ReviewAction::Navigate(direction) => {
                self.navigate_review(&file.path, file.kind, *direction, cx)
            }
            ReviewAction::Stage | ReviewAction::Discard => {
                let entry = self
                    .status
                    .as_ref()
                    .and_then(|status| status.entries.iter().find(|entry| entry.path == file.path))
                    .cloned();
                if let Some(entry) = entry {
                    if *action == ReviewAction::Discard {
                        self.request_discard(vec![entry], window, cx);
                    } else {
                        self.stage_entries(
                            vec![entry],
                            file.kind == DiffKind::WorkingTree,
                            window,
                            cx,
                        );
                    }
                }
            }
            ReviewAction::SelectFile(_) | ReviewAction::SelectParent(_) => {}
        }
    }
}

pub(super) fn git_control(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    icon: Option<&'static str>,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .h(px(32.0))
        .px(px(10.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(theme::edge())
        .bg(theme::chrome())
        .text_size(px(12.0))
        .text_color(if enabled { theme::bone() } else { theme::ash() })
        .when(!enabled, |control| control.opacity(0.45))
        .when(!label.is_empty(), |control| {
            control.tooltip(text_tooltip(label.to_string()))
        })
        .when(enabled, |control| {
            control
                .tab_index(0)
                .cursor_pointer()
                .hover(|style| style.bg(theme::panel_hover()))
                .focus_visible(|style| style.border_color(theme::focus()))
        })
        .when_some(icon, |control, icon| {
            control.child(svg().path(icon).size(px(14.0)).text_color(theme::ash()))
        })
        .when(!label.is_empty(), |control| control.child(label))
}

/// Accent action; falls back to a quiet outline while unavailable.
fn git_primary(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    icon: &'static str,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let foreground = if enabled {
        theme::on_accent()
    } else {
        theme::ash()
    };
    div()
        .id(id)
        .h(px(28.0))
        .px(px(12.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(4.0))
        .border_1()
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(foreground)
        .when(enabled, |button| {
            button
                .border_color(theme::focus())
                .bg(theme::focus())
                .tab_index(0)
                .cursor_pointer()
                .hover(|style| {
                    style
                        .bg(theme::accent_hover())
                        .border_color(theme::accent_hover())
                })
                .focus_visible(|style| style.border_color(theme::on_accent()))
        })
        .when(!enabled, |button| {
            button.border_color(theme::edge()).opacity(0.45)
        })
        .child(
            svg()
                .path(icon)
                .size(px(14.0))
                .flex_shrink_0()
                .text_color(foreground),
        )
        .child(label.into())
}

pub(super) fn git_quiet(control: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    control.border_color(rgba(0)).bg(rgba(0))
}

fn git_icon_button(
    id: impl Into<gpui::ElementId>,
    icon: Option<&'static str>,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    git_quiet(git_control(id, "", None, enabled))
        .size(px(28.0))
        .flex_shrink_0()
        .px_0()
        .when_some(icon, |control, icon| {
            control.child(svg().path(icon).size(px(16.0)).text_color(if enabled {
                theme::bone_dim()
            } else {
                theme::smoke()
            }))
        })
}

fn stage_icon(kind: DiffKind) -> &'static str {
    if kind == DiffKind::WorkingTree {
        "icons/plus.svg"
    } else {
        "icons/minus.svg"
    }
}

const SECTION_ROW_HEIGHT: f32 = 32.0;
const SECTION_GAP: f32 = 8.0;
// Tree metrics match the Files panel so both sidebars read as one tree.
const DISCLOSURE_WIDTH: f32 = 12.0;
const ROW_INSET: f32 = 8.0;
const ROW_ACTION_SIZE: f32 = 24.0;
const ROW_ACTION_GAP: f32 = 2.0;
const ROW_ACTIONS_WIDTH: f32 = ROW_ACTION_SIZE * 2.0 + ROW_ACTION_GAP;

fn disclosure(expanded: bool) -> impl IntoElement {
    div()
        .w(px(DISCLOSURE_WIDTH))
        .flex_shrink_0()
        .flex()
        .items_center()
        .child(panel_icon(if expanded {
            "icons/chevron-down.svg"
        } else {
            "icons/chevron-right.svg"
        }))
}

fn count_label(count: usize) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .font_family(theme::mono())
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .text_color(theme::ash())
        .child(count.to_string())
}

/// Added and removed line counts; zero sides are omitted and unknown counts show nothing.
fn line_counts(stats: Option<project_git::GitLineStats>, conflicted: bool) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .font_family(theme::mono())
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .when(conflicted, |counts| {
            counts.child(div().text_color(theme::error()).child("Conflict"))
        })
        .when_some(stats.filter(|_| !conflicted), |counts, stats| {
            counts
                .when(stats.additions > 0, |counts| {
                    counts.child(
                        div()
                            .text_color(theme::success())
                            .child(format!("+{}", stats.additions)),
                    )
                })
                .when(stats.deletions > 0, |counts| {
                    counts.child(
                        div()
                            .text_color(theme::error())
                            .child(format!("−{}", stats.deletions)),
                    )
                })
        })
}

/// Compact icon action for change rows and section headings; its tooltip names it.
fn row_action(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    enabled: bool,
    focusable: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .size(px(ROW_ACTION_SIZE))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(rgba(0))
        .when(!enabled, |control| control.opacity(0.45))
        .when(enabled, |control| {
            control
                .when(focusable, |control| control.tab_index(0))
                .cursor_pointer()
                .hover(|style| style.bg(theme::panel_hover()))
                .focus_visible(|style| style.border_color(theme::focus()))
        })
        .child(svg().path(icon).size(px(14.0)).text_color(if enabled {
            theme::bone_dim()
        } else {
            theme::smoke()
        }))
}

/// Holds the discard column on rows that cannot discard, keeping actions aligned.
fn action_spacer() -> impl IntoElement {
    div().w(px(ROW_ACTION_SIZE)).flex_shrink_0()
}

impl GitPanel {
    pub(super) fn render_change_row(
        &self,
        index: usize,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let row = &self.rows[index];
        let section = row.path.as_os_str().is_empty();
        let selected = (self.selection_visible || focused) && self.selected == index;
        let entry = row
            .entry
            .and_then(|entry| self.status.as_ref()?.entries.get(entry));
        let content = div()
            .id(("git-row", index))
            .group("git-change-row")
            .debug_selector(move || format!("git-row-{index}"))
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .pl(px(
                chrome::SMALL_GAP + row.depth.saturating_sub(1) as f32 * chrome::TREE_INDENT
            ))
            .pr(px(4.0))
            .flex()
            .items_center()
            .gap(px(chrome::SMALL_GAP))
            .rounded(px(ROW_RADIUS))
            .border_1()
            .border_color(if selected && focused {
                theme::focus()
            } else {
                rgba(0)
            })
            .bg(if selected && focused {
                theme::selection()
            } else if selected {
                theme::panel_hover()
            } else {
                rgba(0)
            })
            .when(!selected, |row| {
                row.hover(|style| style.bg(theme::panel_hover()))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus);
                view.selection_visible = true;
                view.open_change(index, cx);
            }));
        let content = if section {
            self.section_content(content, index, cx)
        } else if let Some(entry) = entry {
            self.file_content(content, index, entry, selected, cx)
        } else {
            self.folder_content(content, index)
        };
        // Later sections get breathing room so each heading starts a new group.
        let spaced = section && index > 0;
        div()
            .h(px(match (section, spaced) {
                (true, true) => SECTION_ROW_HEIGHT + SECTION_GAP,
                (true, false) => SECTION_ROW_HEIGHT,
                _ => GIT_ROW_HEIGHT,
            }))
            .when(spaced, |row| row.pt(px(SECTION_GAP)))
            .w_full()
            .min_w_0()
            .px(px(ROW_INSET))
            .relative()
            // Guides run under each ancestor's chevron: row inset, border, content
            // inset, and half the chevron slot, less half the line width.
            .children((1..row.depth).map(|depth| {
                div()
                    .absolute()
                    .left(px(ROW_INSET
                        + 1.0
                        + chrome::SMALL_GAP
                        + DISCLOSURE_WIDTH / 2.0
                        - 0.5
                        + (depth - 1) as f32 * chrome::TREE_INDENT))
                    .top_0()
                    .bottom_0()
                    .w(px(1.0))
                    .bg(theme::edge_soft())
            }))
            .child(content)
            .into_any_element()
    }

    /// Section heading in the History day-row style: label, count, rule, bulk actions.
    /// The actions share the file rows' action columns.
    fn section_content(
        &self,
        content: gpui::Stateful<gpui::Div>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let row = &self.rows[index];
        let kind = row.kind;
        let working = kind == DiffKind::WorkingTree;
        let expanded = !self.collapsed.contains(&(kind, PathBuf::new()));
        let status = self.status.as_ref();
        // Background refreshes do not dim the actions; their handlers ignore clicks
        // until the refresh lands, so the always-visible headings stay still.
        let available = !self.git_busy() && status.is_some_and(|status| !status.truncated);
        let conflicted = status.is_some_and(|status| {
            status
                .entries
                .iter()
                .any(|entry| entry.conflicted && entry.unstaged())
        });
        content
            .child(disclosure(expanded))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ash())
                    .child(if working { "Changes" } else { "Staged" }),
            )
            .child(count_label(row.count))
            .child(div().flex_1().min_w(px(8.0)).h(px(1.0)).bg(theme::edge()))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(ROW_ACTION_GAP))
                    .child(if working {
                        let discard_enabled = available && !conflicted;
                        row_action("git-discard-all", "icons/undo.svg", discard_enabled, true)
                            .debug_selector(|| "git-discard-all".into())
                            .tooltip(text_tooltip(if conflicted {
                                "Resolve merge conflicts before discarding"
                            } else {
                                "Discard all changes"
                            }))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .when(discard_enabled, |button| {
                                button.on_click(cx.listener(move |view, _, window, cx| {
                                    cx.stop_propagation();
                                    if view.status.as_ref().is_none_or(|status| status.truncated) {
                                        return;
                                    }
                                    let entries = view.review_entries(DiffKind::WorkingTree);
                                    view.request_discard(entries, window, cx);
                                }))
                            })
                            .into_any_element()
                    } else {
                        action_spacer().into_any_element()
                    })
                    .child(
                        row_action(
                            ("git-section-stage", index),
                            stage_icon(kind),
                            available,
                            true,
                        )
                        .tooltip(text_tooltip(if working {
                            "Stage all changes"
                        } else {
                            "Unstage all changes"
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(available, |button| {
                            button.on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                if view.status.as_ref().is_none_or(|status| status.truncated) {
                                    return;
                                }
                                let entries = view.review_entries(kind);
                                view.stage_entries(entries, working, window, cx);
                            }))
                        }),
                    ),
            )
    }

    /// Folder rows mirror the Files tree; a collapsed folder shows how many changes it hides.
    fn folder_content(
        &self,
        content: gpui::Stateful<gpui::Div>,
        index: usize,
    ) -> gpui::Stateful<gpui::Div> {
        let row = &self.rows[index];
        let expanded = !self.collapsed.contains(&(row.kind, row.path.clone()));
        content
            .tooltip(text_tooltip(row.path.to_string_lossy().into_owned()))
            .child(disclosure(expanded))
            .child(project_icon(&row.path, true, expanded))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::bone_dim())
                    .child(row.label.clone()),
            )
            .when(!expanded, |item| item.child(count_label(row.count)))
    }

    /// File names take the Files panel's status colors. Line counts sit flush right;
    /// on hover or selection the stage and discard actions take their place.
    fn file_content(
        &self,
        content: gpui::Stateful<gpui::Div>,
        index: usize,
        entry: &GitEntry,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let row = &self.rows[index];
        let kind = row.kind;
        let working = kind == DiffKind::WorkingTree;
        let marker = entry.marker(kind);
        // Like the headings, row actions ignore background refreshes visually.
        let enabled = !self.git_busy();
        let mut tooltip = format!(
            "{} · {}",
            entry.relative_path.display(),
            git_status_label(marker)
        );
        if let Some(original) = entry.original_path.as_ref().filter(|_| marker == "R") {
            let original = original.strip_prefix(&self.root).unwrap_or(original);
            tooltip.push_str(&format!(" from {}", original.display()));
        }
        let discard_entry = entry.clone();
        let stage_entry = entry.clone();
        content
            .tooltip(text_tooltip(tooltip))
            .child(div().w(px(DISCLOSURE_WIDTH)).flex_shrink_0())
            .child(project_icon(&row.path, false, false))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .text_color(marker_color(marker))
                    .when(marker == "D", |name| name.line_through())
                    .child(filename(&row.path)),
            )
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .min_w(px(ROW_ACTIONS_WIDTH))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        line_counts(entry.stats(kind), entry.conflicted)
                            .when(selected, |counts| counts.invisible())
                            .group_hover("git-change-row", |style| style.invisible()),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .flex()
                            .items_center()
                            .gap(px(ROW_ACTION_GAP))
                            .when(!selected, |actions| actions.invisible())
                            .group_hover("git-change-row", |style| style.visible())
                            .child(if working {
                                let discard_enabled = enabled && !entry.conflicted;
                                row_action(
                                    ("git-discard", index),
                                    "icons/undo.svg",
                                    discard_enabled,
                                    selected,
                                )
                                .tooltip(text_tooltip(if entry.untracked {
                                    "Discard new file · move to Recycle Bin"
                                } else {
                                    "Discard unstaged changes"
                                }))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .when(discard_enabled, |button| {
                                    button.on_click(cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.request_discard(
                                            vec![discard_entry.clone()],
                                            window,
                                            cx,
                                        );
                                    }))
                                })
                                .into_any_element()
                            } else {
                                action_spacer().into_any_element()
                            })
                            .child(
                                row_action(
                                    ("git-stage", index),
                                    stage_icon(kind),
                                    enabled,
                                    selected,
                                )
                                .tooltip(text_tooltip(if working { "Stage" } else { "Unstage" }))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .when(enabled, |button| {
                                    button.on_click(cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.stage_entries(
                                            vec![stage_entry.clone()],
                                            working,
                                            window,
                                            cx,
                                        );
                                    }))
                                }),
                            ),
                    ),
            )
    }

    /// Whether any folder in the change tree is open, so Collapse all has work to do.
    fn has_expanded_folder(&self) -> bool {
        self.rows.windows(2).any(|pair| {
            pair[0].entry.is_none() && pair[0].depth > 0 && pair[1].depth > pair[0].depth
        })
    }

    fn can_push(&self) -> bool {
        let repository = self.repository.as_ref();
        !self.git_busy()
            && !self.loading
            && repository.is_some_and(|repo| {
                repo.head.is_some() && !repo.remotes.is_empty() && repo.ahead != Some(0)
            })
    }

    fn push_label(&self) -> String {
        let repository = self.repository.as_ref();
        if self.operation == Some("Pushing…") {
            "Pushing…".to_string()
        } else if repository.is_some_and(|repo| repo.upstream.is_none()) {
            "Publish".to_string()
        } else if let Some(count) = repository
            .and_then(|repo| repo.ahead)
            .filter(|count| *count > 0)
        {
            format!("Push {count}")
        } else {
            "Push".to_string()
        }
    }

    fn push_tooltip(&self) -> String {
        let repository = self.repository.as_ref();
        if repository.is_some_and(|repo| repo.remotes.is_empty()) {
            "No Git remote configured. Add a remote before pushing.".to_string()
        } else {
            repository
                .and_then(|repo| repo.upstream.as_ref())
                .map(|upstream| format!("Push to {}", upstream.label))
                .unwrap_or_else(|| "Publish this branch to a configured Git remote".to_string())
        }
    }

    fn can_pull(&self) -> bool {
        !self.git_busy()
            && !self.loading
            && self.repository.as_ref().is_some_and(|repo| {
                repo.branch.is_some()
                    && repo.upstream.is_some()
                    && repo.behind.is_some_and(|behind| behind > 0)
            })
    }

    fn pull_label(&self) -> String {
        if self.operation == Some("Pulling…") {
            "Pulling…".to_string()
        } else if let Some(count) = self
            .repository
            .as_ref()
            .and_then(|repo| repo.behind)
            .filter(|count| *count > 0)
        {
            format!("Pull {count}")
        } else {
            "Pull".to_string()
        }
    }

    fn pull_tooltip(&self) -> String {
        self.repository
            .as_ref()
            .and_then(|repo| repo.upstream.as_ref())
            .map(|upstream| format!("Fast-forward pull from {}", upstream.label))
            .unwrap_or_else(|| "Pull from upstream".to_string())
    }

    fn pull_button(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let enabled = self.can_pull();
        git_control("git-pull", "", Some("icons/arrow-down.svg"), enabled)
            .h(px(28.0))
            .child(self.pull_label())
            .tooltip(text_tooltip(self.pull_tooltip()))
            .when(enabled, |button| {
                button.on_click(cx.listener(|view, _, window, cx| view.pull_current(window, cx)))
            })
            .into_any_element()
    }

    fn push_button(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let enabled = self.can_push();
        git_control("git-push", "", Some("icons/arrow-up.svg"), enabled)
            .h(px(28.0))
            .child(self.push_label())
            .tooltip(text_tooltip(self.push_tooltip()))
            .when(enabled, |button| {
                button.on_click(
                    cx.listener(|view, _, window, cx| view.push_current(None, window, cx)),
                )
            })
            .into_any_element()
    }

    /// Branch select in the panel header; the option list floats over the panel.
    fn branch_select(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let enabled = !self.git_busy() && !self.loading && !self.not_repository;
        let branch = self.branch().unwrap_or("No repository").to_owned();
        let open = self.branch_picker;
        // The trigger hugs the branch name so its chevron reads as part of it; a
        // long name truncates before the header actions do.
        div()
            .relative()
            .min_w_0()
            .flex()
            .on_children_prepainted(cx.processor(|view, bounds: Vec<Bounds<Pixels>>, _, _| {
                view.branch_bounds = bounds.first().copied();
            }))
            .child(
                div()
                    .id("choose-branch")
                    .h(px(28.0))
                    .min_w_0()
                    .pl(px(6.0))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if open { theme::edge_hard() } else { rgba(0) })
                    .bg(if open { theme::selection() } else { rgba(0) })
                    .when(enabled, |control| {
                        control
                            .tab_index(0)
                            .cursor_pointer()
                            .hover(move |style| {
                                style.bg(if open {
                                    theme::selection()
                                } else {
                                    theme::panel_hover()
                                })
                            })
                            .active(|style| style.bg(theme::selection()))
                            .focus_visible(|style| style.border_color(theme::focus()))
                    })
                    .tooltip(text_tooltip(if self.not_repository {
                        "No Git repository".to_owned()
                    } else {
                        format!("Switch branch · B\n{branch}")
                    }))
                    .when(enabled, |control| {
                        control.on_click(cx.listener(|view, _, window, cx| {
                            if view.git_busy() || view.loading || view.not_repository {
                                return;
                            }
                            view.toggle_branch_picker();
                            window.focus(&view.focus);
                            cx.notify();
                        }))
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
                    .child(
                        svg()
                            .path(if open {
                                "icons/chevron-up.svg"
                            } else {
                                "icons/chevron-down.svg"
                            })
                            .size(px(12.0))
                            .flex_shrink_0()
                            .text_color(theme::ash()),
                    ),
            )
            .when(open, |select| {
                select.child(
                    div()
                        .absolute()
                        .top(px(28.0 + chrome::MENU_GAP))
                        .left_0()
                        .child(
                            deferred(anchored().snap_to_window().child(self.branch_menu(cx)))
                                .with_priority(1),
                        ),
                )
            })
            .into_any_element()
    }

    /// Commits ahead of and behind the upstream, shown only when out of sync.
    fn sync_status(&self) -> Option<gpui::AnyElement> {
        let repository = self.repository.as_ref()?;
        let upstream = repository.upstream.as_ref()?;
        let ahead = repository.ahead.unwrap_or(0);
        let behind = repository.behind.unwrap_or(0);
        let tooltip = match (ahead, behind) {
            (0, 0) => return None,
            (ahead, 0) => format!(
                "{ahead} commit{} to push to {}",
                plural(ahead),
                upstream.label
            ),
            (0, behind) => format!(
                "{behind} commit{} to pull from {}",
                plural(behind),
                upstream.label
            ),
            (ahead, behind) => format!("{ahead} to push · {behind} to pull · {}", upstream.label),
        };
        Some(
            div()
                .id("git-sync")
                .flex_shrink_0()
                .px(px(4.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .font_family(theme::mono())
                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                .tooltip(text_tooltip(tooltip))
                .when(ahead > 0, |sync| {
                    sync.child(
                        div()
                            .text_color(theme::success())
                            .child(format!("↑{ahead}")),
                    )
                })
                .when(behind > 0, |sync| {
                    sync.child(div().text_color(theme::focus()).child(format!("↓{behind}")))
                })
                .into_any_element(),
        )
    }

    fn branch_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.git_busy() && !self.loading;
        let width = self
            .branch_bounds
            .map_or(chrome::MENU_WIDTH, |bounds| f32::from(bounds.size.width))
            .max(chrome::MENU_WIDTH);
        div()
            .id("branch-list")
            .track_scroll(&self.branch_scroll)
            .occlude()
            .w(px(width))
            .max_h(px(chrome::MENU_MAX_HEIGHT))
            .overflow_y_scroll()
            .p(px(chrome::MENU_INSET))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .font_family(chrome::CHROME_FONT)
            .text_color(theme::bone())
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge_hard())
            .rounded(px(chrome::CONTROL_RADIUS))
            .on_mouse_down_out(cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                // The trigger toggles on its own; closing here would reopen it.
                if view
                    .branch_bounds
                    .is_some_and(|bounds| bounds.contains(&event.position))
                {
                    return;
                }
                view.branch_picker = false;
                view.branch_creating = false;
                view.branch_error = None;
                cx.notify();
            }))
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(2.0))
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                    .text_color(theme::ash())
                    .child("Switch branch"),
            )
            .children(self.branches.iter().enumerate().map(|(index, name)| {
                let chosen = name.clone();
                let current = self.branch() == Some(name.as_str());
                let highlighted = index == self.branch_selected;
                div()
                    .id(("branch-option", index))
                    .h(px(chrome::OPTION_ROW_HEIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if highlighted {
                        theme::edge_hard()
                    } else {
                        rgba(0)
                    })
                    .font_family(theme::mono())
                    .text_size(px(12.0))
                    .line_height(px(20.0))
                    .text_color(if current {
                        theme::bone()
                    } else {
                        theme::bone_dim()
                    })
                    .bg(if highlighted {
                        theme::selection()
                    } else {
                        rgba(0)
                    })
                    .when(enabled, |row| {
                        row.cursor_pointer()
                            .when(!highlighted, |row| {
                                row.hover(|style| style.bg(theme::panel_hover()))
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                window.focus(&view.focus);
                                view.choose_branch(chosen.clone(), cx)
                            }))
                    })
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .when(current, |row| row.child(check_mark()))
            }))
            .when(self.branches.is_empty(), |list| {
                list.child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .text_size(px(12.0))
                        .text_color(theme::ash())
                        .child("No local branches yet."),
                )
            })
            .when(!self.not_repository, |list| {
                let highlighted =
                    !self.branch_creating && self.branch_selected == self.branches.len();
                list.child(
                    div()
                        .mt(px(4.0))
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(theme::edge())
                        .when(!self.branch_creating, |section| {
                            section.child(
                                div()
                                    .id("branch-new")
                                    .h(px(chrome::OPTION_ROW_HEIGHT))
                                    .w_full()
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(if highlighted {
                                        theme::edge_hard()
                                    } else {
                                        rgba(0)
                                    })
                                    .bg(if highlighted {
                                        theme::selection()
                                    } else {
                                        rgba(0)
                                    })
                                    .text_size(px(12.0))
                                    .text_color(theme::bone())
                                    .when(enabled, |row| {
                                        row.cursor_pointer()
                                            .when(!highlighted, |row| {
                                                row.hover(|style| style.bg(theme::panel_hover()))
                                            })
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.begin_create_branch(window, cx)
                                            }))
                                    })
                                    .child(panel_icon("icons/plus.svg"))
                                    .child("New branch…"),
                            )
                        })
                        .when(self.branch_creating, |section| {
                            section.child(
                                div()
                                    .p(px(4.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .on_key_down(cx.listener(
                                        |view, event: &KeyDownEvent, window, cx| {
                                            if event.keystroke.key == "escape" {
                                                view.cancel_create_branch(window, cx);
                                                cx.stop_propagation();
                                            }
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Input::new(&self.branch_input)
                                                        .h(px(28.0))
                                                        .font_family(theme::mono())
                                                        .text_size(px(12.0))
                                                        .disabled(self.switching),
                                                ),
                                            )
                                            .child({
                                                let create_enabled = !self.switching;
                                                git_control(
                                                    "branch-create-submit",
                                                    if self.switching { "…" } else { "Create" },
                                                    None,
                                                    create_enabled,
                                                )
                                                .h(px(28.0))
                                                .px(px(8.0))
                                                .when(create_enabled, |button| {
                                                    button.on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            view.submit_create_branch(window, cx)
                                                        },
                                                    ))
                                                })
                                            }),
                                    )
                                    .when_some(self.branch_error.clone(), |form, error| {
                                        form.child(
                                            div()
                                                .px(px(4.0))
                                                .text_size(px(11.0))
                                                .line_height(px(15.0))
                                                .text_color(theme::error())
                                                .child(error),
                                        )
                                    }),
                            )
                        }),
                )
            })
    }

    fn operation_feedback(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .flex_shrink_0()
            .min_w_0()
            .flex()
            .flex_col()
            .when_some(self.pending_discard.as_ref(), |panel, plan| {
                let (title, subject, detail, confirm) = match plan.files.as_slice() {
                    [file] => (
                        "Discard file changes?",
                        file.path
                            .strip_prefix(&self.root)
                            .unwrap_or(&file.path)
                            .to_string_lossy()
                            .into_owned(),
                        if file.untracked {
                            "Move this new file to the Recycle Bin.".to_owned()
                        } else {
                            "Unstaged edits will be removed. Staged content is kept.".to_owned()
                        },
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
                            0 => "Unstaged edits will be removed. Staged content is kept."
                                .to_owned(),
                            count => format!(
                                "Unstaged edits will be removed and {count} new file{} moved to the Recycle Bin. Staged content is kept.",
                                plural(count)
                            ),
                        },
                        "Discard all",
                    ),
                };
                panel.child(
                    div()
                        .p(px(12.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .border_t_1()
                        .border_color(theme::edge())
                        .bg(theme::chrome())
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
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme::ash())
                                .child(detail),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(
                                    git_control("cancel-git-discard", "Cancel", None, true)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.pending_discard = None;
                                            window.focus(&view.focus);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    git_control(
                                        "confirm-git-discard",
                                        confirm,
                                        Some("icons/undo.svg"),
                                        true,
                                    )
                                    .text_color(theme::error())
                                    .border_color(theme::error())
                                    .on_click(cx.listener(
                                        |view, _, window, cx| view.confirm_discard(window, cx),
                                    )),
                                ),
                        ),
                )
            })
            .when_some(self.operation_error.clone(), |panel, error| {
                panel.child(
                    div()
                        .p(px(12.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme::error())
                                .child(error),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child({
                                    let refresh_enabled = !self.git_busy();
                                    git_control(
                                        "git-error-refresh",
                                        "Refresh",
                                        Some("icons/refresh.svg"),
                                        refresh_enabled,
                                    )
                                    .when(refresh_enabled, |button| {
                                        button.on_click(cx.listener(|view, _, _, cx| {
                                            view.refresh(cx)
                                        }))
                                    })
                                })
                                .child({
                                    let fetch_enabled =
                                        !self.git_busy() && self.repository.is_some();
                                    git_control(
                                        "git-error-fetch",
                                        "Fetch",
                                        Some("icons/refresh.svg"),
                                        fetch_enabled,
                                    )
                                    .when(fetch_enabled, |button| {
                                        button.on_click(cx.listener(|view, _, window, cx| {
                                            view.fetch_current(window, cx)
                                        }))
                                    })
                                })
                                .child({
                                    let dismiss_enabled = !self.git_busy();
                                    git_control(
                                        "dismiss-git-error",
                                        "Dismiss",
                                        None,
                                        dismiss_enabled,
                                    )
                                    .when(dismiss_enabled, |button| {
                                        button.on_click(cx.listener(|view, _, _, cx| {
                                            view.operation_error = None;
                                            cx.notify();
                                        }))
                                    })
                                }),
                        ),
                )
            })
            .when_some(
                self.notice
                    .as_ref()
                    .filter(|_| self.operation_error.is_none()),
                |panel, notice| {
                    panel.child(
                        div()
                            .px(px(12.0))
                            .py(px(6.0))
                            .text_size(px(11.0))
                            .text_color(theme::success())
                            .child(notice.clone()),
                    )
                },
            )
            .into_any_element()
    }

    /// Commit card: a borderless message field over a footer that carries what the
    /// commit will include and the commit and push actions, so they read as one unit.
    /// The footer's left slot also reports background operations, keeping the header still.
    fn composer(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let staged = self.staged_count();
        let changes = self.change_count().unwrap_or(0);
        let can_commit = self.can_commit(cx);
        let committing = self.operation == Some("Committing…");
        let pushing = self.operation == Some("Pushing…");
        let pulling = self.operation == Some("Pulling…");
        let show_push = pushing || self.can_push();
        let show_pull = pulling || self.can_pull();
        let focused =
            gpui::Focusable::focus_handle(self.commit_input.read(cx), cx).is_focused(window);
        // Commit, push, and pull name their own progress on their buttons.
        let operation = self
            .operation
            .filter(|operation| !matches!(*operation, "Committing…" | "Pushing…" | "Pulling…"));
        let summary = match (operation, staged, changes) {
            (Some(operation), _, _) => operation.to_owned(),
            (None, 0, 0) => "Nothing to commit".to_owned(),
            (None, 0, 1) => "Commits 1 change".to_owned(),
            (None, 0, changes) => format!("Commits all {changes} changes"),
            (None, staged, _) => format!("{staged} staged"),
        };
        div()
            .p(px(12.0))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme::edge())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if focused {
                        theme::focus()
                    } else {
                        theme::edge()
                    })
                    .bg(theme::canvas())
                    .when(!focused, |card| {
                        card.hover(|style| style.border_color(theme::edge_hard()))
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
                            .h(px(40.0))
                            .pl(px(10.0))
                            .pr(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                    .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                                    .text_color(theme::ash())
                                    .child(summary),
                            )
                            .when(show_pull, |footer| footer.child(self.composer_pull(cx)))
                            .when(show_push, |footer| footer.child(self.composer_push(cx)))
                            .child(self.composer_commit(can_commit, committing, cx)),
                    ),
            )
            .into_any_element()
    }

    /// Quiet footer action shared by Pull and Push; hidden when idle.
    fn composer_sync_action(
        &self,
        id: &'static str,
        icon: &'static str,
        label: String,
        tooltip: String,
        active: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::AnyElement {
        div()
            .id(id)
            .h(px(28.0))
            .px(px(8.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(rgba(0))
            .text_size(px(12.0))
            .text_color(if active {
                theme::ash()
            } else {
                theme::bone_dim()
            })
            .when(active, |button| button.opacity(0.6))
            .tooltip(text_tooltip(tooltip))
            .when(!active, |button| {
                button
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::panel_hover()))
                    .focus_visible(|style| style.border_color(theme::focus()))
                    .on_click(on_click)
            })
            .child(
                svg()
                    .path(icon)
                    .size(px(14.0))
                    .flex_shrink_0()
                    .text_color(theme::ash()),
            )
            .child(label)
            .into_any_element()
    }

    fn composer_pull(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.composer_sync_action(
            "git-pull",
            "icons/arrow-down.svg",
            self.pull_label(),
            self.pull_tooltip(),
            self.operation == Some("Pulling…"),
            cx.listener(|view, _, window, cx| view.pull_current(window, cx)),
        )
    }

    fn composer_push(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.composer_sync_action(
            "git-push",
            "icons/arrow-up.svg",
            self.push_label(),
            self.push_tooltip(),
            self.operation == Some("Pushing…"),
            cx.listener(|view, _, window, cx| view.push_current(None, window, cx)),
        )
    }

    fn composer_commit(
        &self,
        can_commit: bool,
        committing: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        git_primary(
            "git-commit",
            if committing {
                "Committing…"
            } else {
                "Commit"
            },
            "icons/check.svg",
            can_commit,
        )
        .tooltip(text_tooltip(match (can_commit, self.staged_count()) {
            (true, 0) => "Stage all changes and commit · Ctrl+Enter",
            (true, _) => "Commit staged changes · Ctrl+Enter",
            (false, _) => "Write a message to commit. Resolve any conflicts first.",
        }))
        .when(can_commit, |button| {
            button.on_click(cx.listener(|view, _, window, cx| view.commit_staged(window, cx)))
        })
        .into_any_element()
    }

    /// Shown instead of a status error when the project has no repository yet.
    fn init_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let initializing = self.operation == Some("Initializing…");
        let enabled = !self.git_busy() && !self.loading;
        div()
            .flex_1()
            .min_h_0()
            .px(px(24.0))
            .pb(px(40.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .text_center()
            .child(
                svg()
                    .path("icons/branch.svg")
                    .mb(px(4.0))
                    .size(px(20.0))
                    .text_color(theme::ash()),
            )
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child("No Git repository"),
            )
            .child(
                div()
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                    .text_color(theme::ash())
                    .child("Initialize one to track changes in this folder."),
            )
            .child(
                git_primary(
                    "git-init",
                    if initializing {
                        "Initializing…"
                    } else {
                        "Initialize repository"
                    },
                    "icons/plus.svg",
                    enabled,
                )
                .mt(px(12.0))
                .h(px(32.0))
                .tooltip(text_tooltip("Run git init in this project folder"))
                .when(enabled, |button| {
                    button.on_click(
                        cx.listener(|view, _, window, cx| view.initialize_repository(window, cx)),
                    )
                }),
            )
            .into_any_element()
    }

    /// Empty change list: confirm the tree is clean and offer the next useful step.
    fn clean_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let busy = self.git_busy();
        let repository = self.repository.as_ref();
        let behind = repository.and_then(|repo| repo.behind).unwrap_or(0);
        let ahead = repository.and_then(|repo| repo.ahead).unwrap_or(0);
        let sync = match (ahead, behind) {
            _ if repository.is_some_and(|repo| repo.remotes.is_empty()) => {
                "No remote configured.".to_owned()
            }
            _ if repository.is_some_and(|repo| repo.upstream.is_none()) => {
                "This branch is not published yet.".to_owned()
            }
            (0, 0) => repository
                .and_then(|repo| repo.upstream.as_ref())
                .map_or_else(String::new, |upstream| {
                    format!("In sync with {}.", upstream.label)
                }),
            (ahead, 0) => format!("{ahead} commit{} to push.", plural(ahead)),
            (0, behind) => format!("{behind} commit{} to pull.", plural(behind)),
            (ahead, behind) => format!("{ahead} to push · {behind} to pull."),
        };
        div()
            .flex_1()
            .min_h_0()
            .px(px(24.0))
            .pb(px(40.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .text_center()
            .when(self.loading, |state| {
                state
                    .text_size(px(12.0))
                    .text_color(theme::ash())
                    .child("Reading Git status…")
            })
            .when(!self.loading, |state| {
                state
                    .child(
                        svg()
                            .path("icons/check.svg")
                            .mb(px(4.0))
                            .size(px(20.0))
                            .text_color(theme::success()),
                    )
                    .child(div().font_weight(FontWeight::MEDIUM).child("No changes"))
                    .when(!sync.is_empty(), |state| {
                        state.child(
                            div()
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                                .text_color(theme::ash())
                                .child(sync),
                        )
                    })
                    .when(repository.is_some(), |state| {
                        state.child(
                            div()
                                .mt(px(12.0))
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .gap(px(6.0))
                                .when(
                                    behind > 0 || self.operation == Some("Pulling…"),
                                    |actions| {
                                        actions.child(
                                            git_primary(
                                                "git-clean-pull",
                                                self.pull_label(),
                                                "icons/arrow-down.svg",
                                                self.can_pull(),
                                            )
                                            .h(px(32.0))
                                            .tooltip(text_tooltip(self.pull_tooltip()))
                                            .when(
                                                self.can_pull(),
                                                |button| {
                                                    button.on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            view.pull_current(window, cx)
                                                        },
                                                    ))
                                                },
                                            ),
                                        )
                                    },
                                )
                                .when(
                                    repository.is_some_and(|repo| repo.upstream.is_some()),
                                    |actions| {
                                        actions.child(
                                            git_control(
                                                "git-clean-fetch",
                                                "Fetch",
                                                Some("icons/refresh.svg"),
                                                !busy,
                                            )
                                            .when(
                                                !busy,
                                                |button| {
                                                    button.on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            view.fetch_current(window, cx);
                                                        },
                                                    ))
                                                },
                                            ),
                                        )
                                    },
                                ),
                        )
                    })
            })
            .into_any_element()
    }

    pub(super) fn render_git_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let count = self.change_count().unwrap_or(0);
        let busy = self.git_busy();
        div()
            .id("git-panel")
            .track_focus(&self.focus)
            .tab_index(0)
            .tab_group()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .font_family(chrome::CHROME_FONT)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(13.0))
            .line_height(px(20.0))
            .text_color(theme::bone())
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .h(px(44.0))
                    .px(px(8.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(self.history.visible, |header| {
                        header.child(
                            git_icon_button(
                                "git-back-to-changes",
                                Some("icons/chevron-left.svg"),
                                true,
                            )
                            .tooltip(text_tooltip("Back to changes"))
                            .on_click(
                                cx.listener(|view, _, window, cx| view.toggle_history(window, cx)),
                            ),
                        )
                    })
                    .child(self.branch_select(cx))
                    // History's Push and Pull buttons carry the counts there.
                    .when(!self.history.visible, |header| {
                        header.children(self.sync_status())
                    })
                    .child(div().flex_1())
                    .when(
                        self.history.visible
                            && (self.can_pull() || self.operation == Some("Pulling…")),
                        |header| header.child(self.pull_button(cx)),
                    )
                    .when(self.history.visible, |header| {
                        header.child(self.push_button(cx))
                    })
                    .when(
                        !self.history.visible && self.has_expanded_folder(),
                        |header| {
                            header.child(
                                git_icon_button(
                                    "collapse-git",
                                    Some("icons/collapse-all.svg"),
                                    true,
                                )
                                .tooltip(text_tooltip("Collapse all folders"))
                                .on_click(cx.listener(|view, _, _, cx| view.collapse_all(cx))),
                            )
                        },
                    )
                    .when(!self.history.visible, |header| {
                        let history_enabled = self.repository.is_some();
                        header.child(
                            git_icon_button(
                                "git-history",
                                Some("icons/history.svg"),
                                history_enabled,
                            )
                            .tooltip(text_tooltip("History"))
                            .when(history_enabled, |button| {
                                button.on_click(cx.listener(|view, _, window, cx| {
                                    view.toggle_history(window, cx)
                                }))
                            }),
                        )
                    })
                    .child(
                        git_icon_button("refresh-git", Some("icons/refresh.svg"), !busy)
                            .tooltip(text_tooltip("Refresh · F5"))
                            .when(!busy, |button| {
                                button.on_click(cx.listener(|view, _, _, cx| {
                                    if view.history.visible {
                                        view.history.reload_after_refresh = true;
                                    }
                                    view.refresh(cx);
                                }))
                            }),
                    ),
            )
            .when(self.publish_picker, |panel| {
                panel.child(
                    div()
                        .p(px(12.0))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(div().text_size(px(12.0)).child("Publish branch"))
                        .children(
                            self.repository
                                .as_ref()
                                .into_iter()
                                .flat_map(|repo| repo.remotes.iter())
                                .enumerate()
                                .map(|(index, remote)| {
                                    let remote = remote.clone();
                                    let branch_name = self.branch().unwrap_or("branch").to_owned();
                                    git_quiet(git_control(
                                        ("publish-remote", index),
                                        "",
                                        Some("icons/arrow-up.svg"),
                                        !busy,
                                    ))
                                    .w_full()
                                    .justify_start()
                                    .child(remote.clone())
                                    .tooltip(text_tooltip(format!(
                                        "Publish to {remote}/{branch_name}"
                                    )))
                                    .when(!busy, |button| {
                                        button.on_click(cx.listener(move |view, _, window, cx| {
                                            view.push_current(Some(remote.clone()), window, cx)
                                        }))
                                    })
                                }),
                        )
                        .child(git_control("cancel-publish", "Cancel", None, !busy).when(
                            !busy,
                            |button| {
                                button.on_click(cx.listener(|view, _, _, cx| {
                                    view.publish_picker = false;
                                    cx.notify();
                                }))
                            },
                        )),
                )
            })
            .child(if self.history.visible {
                self.render_history_list(cx)
            } else if self.not_repository {
                self.init_state(cx)
            } else if count == 0 && self.error.is_none() {
                self.clean_state(cx)
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        gpui::list(
                            self.scroll.clone(),
                            cx.processor(|view, index, window, cx| {
                                view.row(index, view.focus.is_focused(window), cx)
                                    .into_any_element()
                            }),
                        )
                        .flex_1()
                        .min_h_0()
                        .min_w_0(),
                    )
                    .when(
                        self.status.as_ref().is_some_and(|status| status.truncated),
                        |panel| panel.child(message("Large change list: some entries are hidden.")),
                    )
                    .into_any_element()
            })
            .when_some(
                self.error.clone().filter(|_| !self.not_repository),
                |panel, error| {
                    panel.child(
                        div()
                            .p(px(12.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme::error())
                                    .child(error),
                            )
                            .child(
                                git_control(
                                    "retry-git-status",
                                    "Retry",
                                    Some("icons/refresh.svg"),
                                    !busy,
                                )
                                .when(!busy, |button| {
                                    button.on_click(cx.listener(|view, _, _, cx| view.refresh(cx)))
                                }),
                            ),
                    )
                },
            )
            .child(self.operation_feedback(cx))
            .when(!self.history.visible && !self.not_repository, |panel| {
                panel.child(self.composer(window, cx))
            })
            .into_any_element()
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}
