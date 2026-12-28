//! Project-owned sidebar state. Directory and Git work runs on background tasks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::{
    AnyElement, Bounds, ClickEvent, ClipboardItem, Context, Div, ElementId, Entity, EventEmitter,
    ExternalPaths, FocusHandle, Focusable, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, Point, Render, Rgba, ScrollStrategy, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Task, UniformListScrollHandle, WeakEntity,
    Window, anchored, deferred, div, img, prelude::*, px, rgba, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::PopupMenu;

use super::controls::{
    self, ButtonVariant, FocusVisible, OnClickIf, check_mark, detail_text, icon_button, icon_svg,
    lazy_tooltip, step_list, text_tooltip,
};
use super::terminal::TerminalView;
use crate::services::file_operations::{self, Operation};
use crate::services::project_files::{self, DirectoryEntry, DirectoryListing};
use crate::services::project_git::{
    self, DiffContent, DiffKind, GitEntry, GitStatus, ReviewFile, workflow,
};
use crate::theme::{self, terminal_manager as chrome};

mod file_actions;
mod git_history;
mod git_workflow;

const ROW_RADIUS: f32 = 4.0;
const PANEL_ICON_SIZE: f32 = 14.0;

#[derive(Clone)]
pub(super) enum ProjectPanelEvent {
    OpenFile(PathBuf),
    OpenDiff {
        file: ReviewFile,
        content: DiffContent,
        activate: bool,
    },
    ToggleSidebar,
    FilesChanged,
    BranchChanged,
    WorktreeChanged,
}

#[derive(Default)]
struct DirectoryState {
    entries: Vec<DirectoryEntry>,
    loading: bool,
    generation: u64,
    error: Option<String>,
    truncated: bool,
}

#[derive(Clone)]
struct FileRow {
    entry: DirectoryEntry,
    depth: usize,
    recovery: bool,
    ignored: bool,
    stem: SharedString,
    ext: Option<SharedString>,
}

impl FileRow {
    fn new(entry: &DirectoryEntry, depth: usize, recovery: bool, ignored: bool) -> Self {
        let (stem, ext) = if recovery {
            (SharedString::default(), None)
        } else {
            split_filename(&entry.name)
        };
        Self {
            entry: entry.clone(),
            depth,
            recovery,
            ignored,
            stem,
            ext,
        }
    }
}

struct FileBrowseState {
    expanded: HashSet<PathBuf>,
    selected: Option<PathBuf>,
    marked: HashSet<PathBuf>,
    scroll: UniformListScrollHandle,
}

#[derive(Default)]
struct FilterState {
    query: String,
    loading: bool,
    generation: u64,
    debounce: Option<Task<()>>,
    cancel: Option<Arc<AtomicBool>>,
    entries: Vec<DirectoryEntry>,
    truncated: bool,
    browse: Option<FileBrowseState>,
}

#[derive(Default)]
struct FilesState {
    directories: HashMap<PathBuf, DirectoryState>,
    expanded: HashSet<PathBuf>,
    rows: Vec<FileRow>,
    selected: usize,
    selection_visible: bool,
    git_markers: HashMap<PathBuf, &'static str>,
    git_ignored: HashSet<PathBuf>,
    marked: HashSet<PathBuf>,
    marked_drag: Option<Arc<Vec<PathBuf>>>,
    anchor: usize,
    operation: Option<Arc<AtomicBool>>,
    operation_error: Option<String>,
    edit: Option<file_actions::NameEdit>,
    watcher: Option<notify::RecommendedWatcher>,
    watch_task: Option<Task<()>>,
    watching: bool,
    hide_hidden: bool,
    root_collapsed: bool,
    filter: FilterState,
    pending_select: Option<PathBuf>,
    context_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
}

pub(super) struct FilesPanel {
    root: PathBuf,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    terminal: WeakEntity<TerminalView>,
    filter_input: Entity<InputState>,
    _filter_subscription: Subscription,
    _focus_subscription: Subscription,
    s: FilesState,
}

impl FilesPanel {
    pub(super) fn new(
        root: PathBuf,
        terminal: WeakEntity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files…"));
        let _filter_subscription = cx.subscribe(&filter_input, |v, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                v.set_filter(input.read(cx).value().to_string(), cx);
            }
        });
        let _focus_subscription = cx.on_focus_out(&focus, window, |v, _, _, cx| {
            let mut changed = v.s.selection_visible || !v.s.marked.is_empty();
            v.clear_selection();
            if v.s.operation.is_none() && v.s.edit.take().is_some() {
                v.s.operation_error = None;
                changed = true;
            }
            if changed {
                cx.notify();
            }
        });
        Self {
            root,
            focus,
            scroll: UniformListScrollHandle::new(),
            terminal,
            filter_input,
            _filter_subscription,
            _focus_subscription,
            s: FilesState::default(),
        }
    }

    fn clear_selection(&mut self) {
        self.s.marked.clear();
        self.s.selection_visible = false;
        self.sync_marked_drag();
    }

    pub(super) fn activate(&mut self, cx: &mut Context<Self>) {
        self.start_watching(cx);
        if !self.s.directories.contains_key(&self.root) {
            self.load_dirs(vec![self.root.clone()], cx);
        }
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(cx);
        if !self.s.rows.is_empty() {
            self.s.selection_visible = true;
            if self.s.marked.is_empty() {
                self.select(self.s.selected, false, false, self.s.selected);
            }
        }
        window.focus(&self.focus);
        cx.notify();
    }

    fn sync_marked_drag(&mut self) {
        self.s.marked_drag = (!self.s.marked.is_empty()).then(|| Arc::new(self.selected_paths()));
    }

    fn restore_selected(&self, path: Option<&Path>, fallback: usize) -> usize {
        path.and_then(|p| self.s.rows.iter().position(|r| r.entry.path == p))
            .unwrap_or(fallback)
    }

    fn set_filter(&mut self, query: String, cx: &mut Context<Self>) {
        let query = query.trim().to_owned();
        if self.s.filter.query == query {
            return;
        }
        if self.s.filter.query.is_empty() && !query.is_empty() {
            self.s.root_collapsed = false;
            self.s.filter.browse = Some(FileBrowseState {
                expanded: self.s.expanded.clone(),
                selected: self
                    .s
                    .rows
                    .get(self.s.selected)
                    .map(|r| r.entry.path.clone()),
                marked: self.s.marked.clone(),
                scroll: self.scroll.clone(),
            });
            self.scroll = UniformListScrollHandle::new();
        }
        cancel_flag(&mut self.s.filter.cancel);
        let rev = self.s.filter.generation + 1;
        if query.is_empty() {
            let browse = self.s.filter.browse.take();
            self.s.filter = FilterState {
                generation: rev,
                ..Default::default()
            };
            if let Some(st) = browse {
                self.s.expanded = st.expanded;
                self.scroll = st.scroll;
                self.rebuild_rows();
                let visible: HashSet<&Path> =
                    self.s.rows.iter().map(|r| r.entry.path.as_path()).collect();
                self.s.marked = st
                    .marked
                    .into_iter()
                    .filter(|p| visible.contains(p.as_path()))
                    .collect();
                self.s.selection_visible = !self.s.marked.is_empty();
                self.sync_marked_drag();
                self.s.selected = self.restore_selected(st.selected.as_deref(), 0);
            } else {
                self.rebuild_rows();
            }
        } else {
            self.s.filter.query = query;
            self.s.filter.generation = rev;
            self.s.filter.loading = true;
            self.s.filter.debounce = Some(cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let _ = view.update(cx, |v, cx| {
                    if v.s.filter.generation == rev && !v.s.filter.query.is_empty() {
                        v.search_files(cx);
                    }
                });
            }));
        }
        cx.notify();
    }

    fn search_files(&mut self, cx: &mut Context<Self>) {
        self.s.filter.generation += 1;
        let rev = self.s.filter.generation;
        cancel_flag(&mut self.s.filter.cancel);
        let cancel = Arc::new(AtomicBool::new(false));
        self.s.filter.cancel = Some(cancel.clone());
        self.s.filter.loading = true;
        let (root, query) = (self.root.clone(), self.s.filter.query.clone());
        spawn_bg(
            cx,
            move || project_files::filter_files(&root, &query, &cancel),
            move |v, res, cx| {
                if rev != v.s.filter.generation {
                    return;
                }
                v.s.filter.loading = false;
                match res {
                    Ok(list) => {
                        v.s.expanded.extend(
                            list.entries
                                .iter()
                                .filter(|e| e.is_dir)
                                .map(|e| e.path.clone()),
                        );
                        v.s.filter.entries = list.entries;
                        v.s.filter.truncated = list.truncated;
                        v.rebuild_rows();
                    }
                    Err(err) => v.s.operation_error = Some(err.to_string()),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.s.filter.query.is_empty() {
            self.s.filter.debounce = None;
            return self.search_files(cx);
        }
        let mut dirs = Vec::with_capacity(1 + self.s.expanded.len());
        dirs.push(self.root.clone());
        dirs.extend(self.s.expanded.iter().cloned());
        self.load_dirs(dirs, cx);
    }

    pub(super) fn clear_git_status(&mut self, cx: &mut Context<Self>) {
        if self.s.git_markers.is_empty() && self.s.git_ignored.is_empty() {
            return;
        }
        self.s.git_markers.clear();
        self.s.git_ignored.clear();
        self.s.rows.iter_mut().for_each(|r| r.ignored = false);
        cx.notify();
    }

    pub(super) fn set_git_status(&mut self, status: &GitStatus, cx: &mut Context<Self>) {
        self.s.git_markers.clear();
        for entry in &status.entries {
            let m = git_marker(entry);
            self.s.git_markers.insert(entry.path.clone(), m);
            let anc = entry
                .path
                .ancestors()
                .skip(1)
                .take_while(|p| *p != self.root && p.starts_with(&self.root));
            for p in anc {
                self.s
                    .git_markers
                    .entry(p.to_path_buf())
                    .and_modify(|cur| {
                        if marker_meta(m).2 > marker_meta(cur).2 {
                            *cur = m;
                        }
                    })
                    .or_insert(m);
            }
        }
        self.s.git_ignored = status.ignored.iter().cloned().collect();
        for row in &mut self.s.rows {
            row.ignored = is_git_ignored(&self.root, &self.s.git_ignored, &row.entry.path);
        }
        cx.notify();
    }

    /// Reads one or more directories in a single worker batch and applies all results at once.
    fn load_dirs(&mut self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        let revs: Vec<_> = dirs
            .iter()
            .map(|dir| {
                let st = self.s.directories.entry(dir.clone()).or_default();
                st.generation += 1;
                st.loading = true;
                st.error = None;
                st.generation
            })
            .collect();
        let root = self.root.clone();
        spawn_bg(
            cx,
            move || project_files::list_directories_batch(&root, &dirs),
            move |v, res, cx| {
                let mut changed = false;
                for ((path, result), rev) in res.into_iter().zip(revs) {
                    let Some(st) =
                        v.s.directories
                            .get_mut(&path)
                            .filter(|s| s.generation == rev)
                    else {
                        continue;
                    };
                    st.loading = false;
                    match result {
                        Ok(DirectoryListing { entries, truncated }) => {
                            st.entries = entries;
                            st.truncated = truncated;
                        }
                        Err(err) => st.error = Some(err.to_string()),
                    }
                    changed = true;
                }
                if changed {
                    v.rebuild_rows();
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn append_rows(&self, path: &Path, depth: usize, parent_ignored: bool, out: &mut Vec<FileRow>) {
        let Some(dir) = self.s.directories.get(path) else {
            return;
        };
        for entry in &dir.entries {
            if self.s.hide_hidden && entry.name.starts_with('.') {
                continue;
            }
            let ignored = parent_ignored || self.s.git_ignored.contains(&entry.path);
            out.push(FileRow::new(entry, depth, false, ignored));
            if entry.is_dir && self.s.expanded.contains(&entry.path) {
                if self
                    .s
                    .directories
                    .get(&entry.path)
                    .is_some_and(|st| st.error.is_some())
                {
                    out.push(FileRow::new(entry, depth + 1, true, false));
                }
                if !entry.is_symlink {
                    self.append_rows(&entry.path, depth + 1, ignored, out);
                }
            }
        }
    }

    fn rebuild_rows(&mut self) {
        let sel_path = self
            .s
            .rows
            .get(self.s.selected)
            .map(|r| r.entry.path.clone());
        if !self.s.filter.query.is_empty() {
            let dirs: HashSet<&Path> = self
                .s
                .filter
                .entries
                .iter()
                .filter(|e| e.is_dir)
                .map(|e| e.path.as_path())
                .collect();
            self.s.rows = self
                .s
                .filter
                .entries
                .iter()
                .filter_map(|e| {
                    let rel = e.path.strip_prefix(&self.root).unwrap_or(&e.path);
                    let hidden = self.s.hide_hidden
                        && rel
                            .components()
                            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
                    let collapsed = e
                        .path
                        .ancestors()
                        .skip(1)
                        .take_while(|p| *p != self.root)
                        .any(|p| !self.s.expanded.contains(p) && dirs.contains(p));
                    (!hidden && !collapsed).then(|| {
                        let depth = rel.components().count().saturating_sub(1);
                        let ign = is_git_ignored(&self.root, &self.s.git_ignored, &e.path);
                        FileRow::new(e, depth, false, ign)
                    })
                })
                .collect();
        } else {
            let mut rows = std::mem::take(&mut self.s.rows);
            rows.clear();
            self.append_rows(&self.root, 0, false, &mut rows);
            self.s.rows = rows;
        }
        let visible: HashSet<&Path> = self.s.rows.iter().map(|r| r.entry.path.as_path()).collect();
        self.s.marked.retain(|p| visible.contains(p.as_path()));
        if let Some(target) = self.s.pending_select.as_ref()
            && let Some(idx) = self.s.rows.iter().position(|r| &r.entry.path == target)
        {
            self.s.pending_select = None;
            self.select(idx, false, false, idx);
            self.s.selection_visible = true;
            return self.scroll.scroll_to_item(idx, ScrollStrategy::Center);
        }
        let fallback = self.s.selected.min(self.s.rows.len().saturating_sub(1));
        self.s.selected = self.restore_selected(sel_path.as_deref(), fallback);
        if self.s.marked.is_empty() {
            self.s.selection_visible = false;
        }
        self.sync_marked_drag();
    }

    fn open_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.s.rows.get(index).cloned() else {
            return;
        };
        self.s.selected = index;
        if row.recovery {
            self.load_dirs(vec![row.entry.path], cx);
        } else if !row.entry.is_dir {
            cx.emit(ProjectPanelEvent::OpenFile(row.entry.path));
        } else if !row.entry.is_symlink {
            if !self.s.expanded.remove(&row.entry.path) {
                self.s.expanded.insert(row.entry.path.clone());
                if !self.s.directories.contains_key(&row.entry.path) {
                    self.load_dirs(vec![row.entry.path], cx);
                }
            }
            self.rebuild_rows();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        if self.s.root_collapsed {
            match key {
                "right" | "enter" | "space" | "down" => self.s.root_collapsed = false,
                "f5" => {
                    self.refresh(cx);
                    return cx.stop_propagation();
                }
                "escape" => {
                    self.s.edit = None;
                    self.s.operation_error = None;
                    self.clear_selection();
                }
                _ => return,
            }
            cx.stop_propagation();
            return cx.notify();
        }
        if self.file_shortcut(event, window, cx) {
            return;
        }
        let prev = self.s.selected;
        let cur = self.s.selection_visible.then_some(self.s.selected);
        if let Some(next) = step_list(cur, self.s.rows.len(), key) {
            self.s.selected = next;
        } else {
            let active_row = self
                .s
                .selection_visible
                .then(|| self.s.rows.get(self.s.selected))
                .flatten();
            match (key, active_row) {
                ("f5", _) => {
                    self.refresh(cx);
                    cx.stop_propagation();
                    return;
                }
                ("enter" | "space", Some(_)) => self.open_row(self.s.selected, cx),
                ("right", Some(r))
                    if r.entry.is_dir && !self.s.expanded.contains(&r.entry.path) =>
                {
                    self.open_row(self.s.selected, cx);
                }
                ("right", Some(r)) if r.entry.is_dir => {
                    self.s.selected =
                        (self.s.selected + 1).min(self.s.rows.len().saturating_sub(1));
                }
                ("left", Some(r)) if self.s.expanded.contains(&r.entry.path) => {
                    self.open_row(self.s.selected, cx);
                }
                ("left", Some(r)) => {
                    if let Some(p) = r.entry.path.parent()
                        && let Some(i) = self.s.rows.iter().position(|row| row.entry.path == p)
                    {
                        self.s.selected = i;
                    }
                }
                ("left" | "right", _) => {}
                _ => return,
            }
        }
        self.select(
            self.s.selected,
            false,
            event.keystroke.modifiers.shift,
            prev,
        );
        self.s.selection_visible = !self.s.marked.is_empty();
        self.scroll
            .scroll_to_item(self.s.selected, ScrollStrategy::Center);
        cx.stop_propagation();
        cx.notify();
    }

    fn with_file_drop(
        &self,
        el: Stateful<Div>,
        dest: PathBuf,
        border_only: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (hover, ext) = (dest.clone(), dest.clone());
        el.drag_over::<file_actions::FileDrag>(move |s, d, w, _| {
            if file_actions::accepts_drop(&d.paths, &hover, !w.modifiers().control) {
                if border_only {
                    s.border_color(theme::focus())
                } else {
                    s.bg(theme::selection())
                }
            } else {
                s
            }
        })
        .drag_over::<ExternalPaths>(move |s, _, _, _| {
            if border_only {
                s.border_color(theme::focus())
            } else {
                s.bg(theme::selection())
            }
        })
        .on_drop(cx.listener(move |v, d: &file_actions::FileDrag, w, cx| {
            cx.stop_propagation();
            let cut = !w.modifiers().control;
            if file_actions::accepts_drop(&d.paths, &dest, cut) {
                let op = Operation::Transfer {
                    paths: (*d.paths).clone(),
                    destination: dest.clone(),
                    cut,
                };
                v.perform(op, w, cx);
            }
        }))
        .on_drop(cx.listener(move |v, d: &ExternalPaths, w, cx| {
            let op = Operation::Transfer {
                paths: d.paths().to_vec(),
                destination: ext.clone(),
                cut: false,
            };
            v.perform(op, w, cx);
            cx.stop_propagation();
        }))
    }

    fn row(&self, index: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.s.rows[index];
        if row.recovery {
            let path = row.entry.path.clone();
            return div()
                .row(8.0)
                .h(px(chrome::TREE_ROW_HEIGHT))
                .px_lr(24.0 + row.depth as f32 * chrome::TREE_INDENT, 8.0)
                .child(
                    detail_text("Folder unavailable")
                        .flex_min()
                        .truncate()
                        .text_color(theme::error()),
                )
                .child(quiet_btn(("retry-dir", index), "Retry", true).on_act(
                    true,
                    cx,
                    move |v, _, cx| v.load_dirs(vec![path.clone()], cx),
                ))
                .into_any_element();
        }
        let marker = self.s.git_markers.get(&row.entry.path).copied();
        let ignored = marker.is_none() && row.ignored;
        let tip_path = row.entry.path.clone();
        let loading = self
            .s
            .directories
            .get(&row.entry.path)
            .is_some_and(|st| st.loading);
        let expanded = self.s.expanded.contains(&row.entry.path);
        let is_marked = self.s.marked.contains(&row.entry.path);
        let selected = is_marked;
        let color = match marker {
            Some(m) => marker_meta(m).0,
            None if ignored && selected => theme::ash(),
            None if ignored => theme::git_ignored(),
            None => theme::bone(),
        };
        let drag = file_actions::FileDrag {
            paths: is_marked
                .then(|| self.s.marked_drag.clone())
                .flatten()
                .unwrap_or_else(|| Arc::new(vec![row.entry.path.clone()])),
        };
        let pl = chrome::SMALL_GAP + row.depth as f32 * chrome::TREE_INDENT;
        let inner = list_row_surface(
            ("file-row", index),
            selected,
            focused,
            pl,
            12.0,
            chrome::SMALL_GAP,
        )
        .debug_selector(move || format!("explorer-row-{index}"))
        .text_color(color)
        .tooltip(lazy_tooltip(move || {
            let p = tip_path.to_string_lossy();
            match marker {
                Some(m) => format!("{p} · {}", marker_meta(m).1).into(),
                None if ignored => format!("{p} · ignored").into(),
                None => p.into_owned().into(),
            }
        }))
        .on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |v, e: &MouseDownEvent, w, cx| {
                v.open_context_menu(index, e.position, w, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |v, e: &MouseDownEvent, w, cx| {
                cx.stop_propagation();
                if v.s.operation.is_none() && v.s.edit.take().is_some() {
                    v.s.operation_error = None;
                }
                w.focus(&v.focus);
                let m = e.modifiers;
                let unmarked =
                    v.s.rows
                        .get(index)
                        .is_none_or(|r| !v.s.marked.contains(&r.entry.path));
                if m.control || m.shift || unmarked {
                    v.select(index, m.control, m.shift, v.s.selected);
                }
                v.s.selection_visible = !v.s.marked.is_empty();
                cx.notify();
            }),
        )
        .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
            if !e.modifiers().control && !e.modifiers().shift {
                v.select(index, false, false, index);
                v.s.selection_visible = !v.s.marked.is_empty();
                if v.s.rows.get(index).is_some_and(|r| r.entry.is_dir) || e.click_count() == 2 {
                    v.open_row(index, cx);
                }
            }
            cx.notify();
        }));
        let inner = self
            .with_file_drop(inner, entry_dir(&row.entry, &self.root), false, cx)
            .child(
                div()
                    .row(0.0)
                    .w(px(12.0))
                    .flex_shrink_0()
                    .children(row.entry.is_dir.then(|| panel_icon(chevron_icon(expanded)))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .when(ignored, |el| el.opacity(0.55))
                    .child(project_icon(&row.entry.path, row.entry.is_dir, expanded)),
            )
            .child(
                div()
                    .flex_min()
                    .truncate()
                    .child(render_filename(row.stem.clone(), row.ext.clone())),
            )
            .children(row.entry.is_symlink.then(|| row_metadata("link", selected)))
            .children(loading.then(|| row_metadata("Refreshing…", selected)));
        row_wrap(chrome::TREE_ROW_HEIGHT, chrome::COMPACT_GAP, inner).into_any_element()
    }

    fn on_filter_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                if !self.s.filter.query.is_empty() {
                    self.filter_input
                        .update(cx, |i, cx| i.set_value("", window, cx));
                }
                window.focus(&self.focus);
                cx.stop_propagation();
            }
            "down" if !self.s.rows.is_empty() => {
                self.s.selection_visible = true;
                self.select(0, false, false, 0);
                window.focus(&self.focus);
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }
}

impl EventEmitter<ProjectPanelEvent> for FilesPanel {}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.s.directories.get(&self.root);
        let loading = status.is_none_or(|st| st.loading);
        let error = status.and_then(|st| st.error.clone());
        let root_name = self
            .root
            .file_name()
            .unwrap_or(self.root.as_os_str())
            .to_string_lossy()
            .into_owned();
        let root_header = div()
            .id("project-root")
            .group("project-root")
            .row(chrome::SMALL_GAP)
            .tab_index(0)
            .mx(px(chrome::COMPACT_GAP))
            .px_lr(chrome::COMPACT_GAP, 4.0)
            .h(px(34.0))
            .flex_shrink_0()
            .box_border(ROW_RADIUS, rgba(0), rgba(0))
            .cursor_pointer()
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .hover(|s| s.bg(theme::panel_hover()))
            .focus_visible(|s| s.border_color(theme::focus()))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|v, e: &MouseDownEvent, w, cx| {
                    v.open_root_context_menu(e.position, w, cx);
                    cx.stop_propagation();
                }),
            )
            .on_act(true, cx, |v, w, cx| {
                if v.s.operation.is_none() && v.s.edit.take().is_some() {
                    v.s.operation_error = None;
                }
                v.clear_selection();
                v.s.root_collapsed = !v.s.root_collapsed;
                w.focus(&v.focus);
                cx.notify();
            });
        let root_header = self
            .with_file_drop(root_header, self.root.clone(), false, cx)
            .child(
                icon_svg(
                    chevron_icon(!self.s.root_collapsed),
                    PANEL_ICON_SIZE,
                    theme::ash(),
                )
                .group_hover("project-root", |s| s.text_color(theme::bone())),
            )
            .child(div().flex_min().truncate().child(root_name))
            .children(loading.then(|| row_metadata("Refreshing…", false)))
            .child(self.toolbar(cx));
        let has_query = !self.s.filter.query.is_empty();
        let empty_msg = (self.s.rows.is_empty() && error.is_none()).then(|| {
            if self.s.filter.loading {
                "Filtering files…".into()
            } else if loading {
                "Loading files…".into()
            } else if has_query {
                format!(
                    "No files match “{}”. Try another name or clear the filter.",
                    self.s.filter.query
                )
                .into()
            } else {
                SharedString::new_static("This folder is empty.")
            }
        });
        let notices = [
            empty_msg,
            (!self.s.rows.is_empty() && self.s.filter.loading).then_some("Filtering files…".into()),
            (self.s.filter.truncated && has_query).then_some(
                "Search limit reached or a folder was unavailable. Refine the filter to narrow the results."
                    .into(),
            ),
        ];
        let op_error = self
            .s
            .operation_error
            .clone()
            .filter(|_| self.s.edit.is_none());
        let truncated = self.s.directories.values().any(|st| st.truncated);

        let tree_area = div()
            .id("file-tree-area")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgba(0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    if v.s.operation.is_none() && v.s.edit.take().is_some() {
                        v.s.operation_error = None;
                    }
                    v.clear_selection();
                    w.focus(&v.focus);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|v, e: &MouseDownEvent, w, cx| {
                    v.open_root_context_menu(e.position, w, cx);
                    cx.stop_propagation();
                }),
            );
        let tree_area = self
            .with_file_drop(tree_area, self.root.clone(), true, cx)
            .child(
                uniform_list(
                    "file-tree",
                    if self.s.root_collapsed {
                        0
                    } else {
                        self.s.rows.len()
                    },
                    cx.processor(|v, range: std::ops::Range<usize>, w, cx| {
                        let focused = v.focus.is_focused(w);
                        range.map(|i| v.row(i, focused, cx)).collect::<Vec<_>>()
                    }),
                )
                .pt(px(4.0))
                .track_scroll(self.scroll.clone())
                .flex_1()
                .min_h_0(),
            );

        panel_shell("files-panel", &self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .on_action(cx.listener(|v, _: &gpui_component::input::Escape, w, cx| {
                        if !v.s.filter.query.is_empty() {
                            v.filter_input.update(cx, |i, cx| i.set_value("", w, cx));
                        }
                        w.focus(&v.focus);
                        cx.stop_propagation();
                    }))
                    .on_key_down(cx.listener(Self::on_filter_key))
                    .child(filter_field(&self.filter_input, 12.0, 8.0)),
            )
            .children(self.s.edit.as_ref().map(|e| {
                e.render(
                    &self.root,
                    self.s.operation.is_some(),
                    self.s.operation_error.as_deref(),
                    cx,
                )
            }))
            .child(root_header)
            .child(tree_area)
            .children(notices.into_iter().flatten().map(message))
            .children(
                (has_query && self.s.rows.is_empty() && !self.s.filter.loading).then(|| {
                    quiet_btn("clear-file-filter", "Clear filter", true).on_act(
                        true,
                        cx,
                        |v, w, cx| {
                            v.filter_input.update(cx, |i, cx| i.set_value("", w, cx));
                        },
                    )
                }),
            )
            .children(error.map(|err| {
                let btn =
                    quiet_btn("retry-file-root", "Retry", true)
                        .on_act(true, cx, |v, _, cx| v.load_dirs(vec![v.root.clone()], cx));
                error_banner(err, btn)
            }))
            .children(op_error.map(|err| {
                let btn = quiet_btn("dismiss-file-error", "Dismiss", true).on_act(
                    true,
                    cx,
                    |v, w, cx| {
                        v.s.operation_error = None;
                        w.focus(&v.focus);
                        cx.notify();
                    },
                );
                error_banner(err, btn)
            }))
            .children(truncated.then(|| message("Large folder: showing the first 2,000 entries.")))
            .children(self.s.context_menu.as_ref().map(|(menu, pos, _)| {
                let el = div()
                    .id("explorer-context-menu")
                    .debug_selector(|| "explorer-context-menu".into())
                    .child(menu.clone());
                deferred(
                    anchored()
                        .position(*pos)
                        .snap_to_window_with_margin(px(8.0))
                        .child(el),
                )
                .with_priority(1)
            }))
    }
}

#[derive(Default)]
struct BranchPickerState {
    open: bool,
    selected: usize,
    scroll: gpui::ScrollHandle,
    bounds: Option<Bounds<Pixels>>,
    creating: bool,
    error: Option<String>,
}

impl BranchPickerState {
    fn close(&mut self) {
        self.open = false;
        self.creating = false;
        self.error = None;
    }
}

#[derive(Default)]
struct StatusCache {
    staged_indices: Vec<usize>,
    working_indices: Vec<usize>,
    staged_count: usize,
    has_conflicts: bool,
    has_unstaged_conflicts: bool,
}

#[derive(Default)]
struct GitState {
    commit_has_text: bool,
    repository: Option<workflow::Repository>,
    operation: Option<&'static str>,
    operation_error: Option<String>,
    notice: Option<String>,
    notice_generation: u64,
    notice_task: Option<Task<()>>,
    pending_discard: Option<workflow::DiscardPlan>,
    publish_picker: bool,
    publish_trigger_bounds: Option<Bounds<Pixels>>,
    review_file: Option<ReviewFile>,
    refresh_review: bool,
    rows: Vec<project_git::ChangeRow>,
    collapsed: HashSet<(DiffKind, PathBuf)>,
    branches: Vec<String>,
    branch_picker: BranchPickerState,
    status: Option<Arc<GitStatus>>,
    status_cache: StatusCache,
    status_revision: u64,
    loading: bool,
    refresh_pending: bool,
    generation: u64,
    diff_generation: u64,
    error: Option<String>,
    /// The last status read found no enclosing repository; offer `git init`.
    not_repository: bool,
    selected: usize,
    selection_visible: bool,
}

pub(super) struct GitPanel {
    root: Arc<PathBuf>,
    commit_input: Entity<InputState>,
    _commit_subscription: Subscription,
    history: git_workflow::HistoryState,
    terminal: WeakEntity<TerminalView>,
    branch_input: Entity<InputState>,
    _branch_subscription: Subscription,
    _focus_subscription: Subscription,
    focus: FocusHandle,
    scroll: gpui::ListState,
    s: GitState,
}

impl GitPanel {
    pub(super) fn status(&self) -> Option<&GitStatus> {
        self.s.status.as_deref()
    }

    pub(super) fn status_revision(&self) -> u64 {
        self.s.status_revision
    }

    pub(super) fn branch(&self) -> Option<&str> {
        self.s.status.as_ref().map(|s| s.branch.as_str())
    }

    pub(super) fn change_count(&self) -> Option<usize> {
        self.s.status.as_ref().map(|s| s.entries.len())
    }

    /// Commits ahead of and behind the upstream, when the branch tracks one.
    pub(super) fn sync_counts(&self) -> Option<(usize, usize)> {
        let r = self.s.repository.as_ref()?;
        r.upstream.as_ref()?;
        Some((r.ahead.unwrap_or(0), r.behind.unwrap_or(0)))
    }

    pub(super) fn new(
        root: PathBuf,
        terminal: WeakEntity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(2)
                .placeholder("Commit message")
        });
        let _commit_subscription = cx.subscribe_in(
            &commit_input,
            window,
            |v, input, ev: &InputEvent, w, cx| match ev {
                InputEvent::PressEnter { secondary: true } => {
                    v.commit_staged(w, cx);
                    cx.notify();
                }
                InputEvent::Change => {
                    let has_text = !input.read(cx).value().trim().is_empty();
                    if has_text != v.s.commit_has_text {
                        v.s.commit_has_text = has_text;
                        cx.notify();
                    }
                }
                InputEvent::Focus => {
                    if v.s.selection_visible {
                        v.s.selection_visible = false;
                    }
                    cx.notify();
                }
                _ => cx.notify(),
            },
        );
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("New branch name…"));
        let _branch_subscription = cx.subscribe_in(
            &branch_input,
            window,
            |v, _, ev: &InputEvent, w, cx| match ev {
                InputEvent::PressEnter { .. } => v.submit_create_branch(w, cx),
                InputEvent::Change if v.s.branch_picker.error.is_some() => {
                    v.s.branch_picker.error = None;
                    cx.notify();
                }
                _ => {}
            },
        );
        let _focus_subscription = cx.on_focus_out(&focus, window, |v, _, _, cx| {
            let changed = std::mem::take(&mut v.s.selection_visible)
                | std::mem::take(&mut v.s.publish_picker)
                | v.s.pending_discard.take().is_some();
            if changed {
                cx.notify();
            }
        });
        Self {
            root: Arc::new(root),
            commit_input,
            _commit_subscription,
            history: git_workflow::HistoryState::new(),
            terminal,
            branch_input,
            _branch_subscription,
            _focus_subscription,
            focus,
            scroll: gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.0)),
            s: GitState::default(),
        }
    }

    pub(super) fn activate(&mut self, cx: &mut Context<Self>) {
        if self.s.status.is_none() && !self.s.loading {
            self.refresh(cx);
        }
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(cx);
        self.s.selection_visible = controls::keyboard_in_use() && !self.s.rows.is_empty();
        window.focus(&self.focus);
        cx.notify();
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.s.loading || self.s.operation.is_some() {
            self.s.refresh_pending = true;
            return;
        }
        self.s.refresh_pending = false;
        self.s.generation += 1;
        let rev = self.s.generation;
        self.s.loading = true;
        self.s.error = None;
        let root = self.root.clone();
        spawn_bg(
            cx,
            move || project_git::read_panel_snapshot(&root),
            move |v, res, cx| {
                if v.s.generation != rev {
                    return;
                }
                v.s.loading = false;
                match res {
                    Ok((status, branches, repo)) => {
                        v.s.not_repository = false;
                        let changed = v.s.repository.as_ref().is_none_or(|o| {
                            (o.head.as_deref(), o.upstream.as_ref(), o.ahead, o.behind)
                                != (
                                    repo.head.as_deref(),
                                    repo.upstream.as_ref(),
                                    repo.ahead,
                                    repo.behind,
                                )
                        });
                        v.s.status_revision += u64::from(v.s.status.as_deref() != Some(&status));
                        v.s.branches = branches;
                        v.s.repository = Some(repo);
                        v.s.status = Some(Arc::new(status));
                        v.rebuild_status_cache();
                        v.rebuild_changes();
                        let reload = std::mem::take(&mut v.history.reload_after_refresh);
                        if v.history.visible && (changed || v.history.anchor.is_none() || reload) {
                            v.load_history(false, cx);
                        }
                        if std::mem::take(&mut v.s.refresh_review) {
                            v.refresh_active_review(cx);
                        }
                    }
                    Err((missing, err)) => {
                        v.s.not_repository = missing;
                        v.history.reload_after_refresh = false;
                        if missing {
                            v.s.repository = None;
                            v.s.status_revision += u64::from(v.s.status.take().is_some());
                            v.s.branches.clear();
                            v.s.status_cache = StatusCache::default();
                            v.rebuild_changes();
                        }
                        v.s.error = Some(err);
                    }
                }
                if v.s.refresh_pending {
                    v.refresh(cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn rebuild_status_cache(&mut self) {
        let Some(status) = self.s.status.as_deref() else {
            self.s.status_cache = StatusCache::default();
            return;
        };
        let mut cache = StatusCache::default();
        for e in &status.entries {
            cache.staged_count += usize::from(e.staged());
            cache.has_conflicts |= e.conflicted;
            cache.has_unstaged_conflicts |= e.conflicted && e.unstaged();
        }
        for row in project_git::change_rows(status, &HashSet::new()) {
            if let Some(i) = row.entry {
                match row.kind {
                    DiffKind::Staged => cache.staged_indices.push(i),
                    DiffKind::WorkingTree => cache.working_indices.push(i),
                }
            }
        }
        self.s.status_cache = cache;
    }

    fn entry_at(&self, index: usize) -> Option<GitEntry> {
        self.s.status.as_deref()?.entries.get(index).cloned()
    }

    fn entry_by_path(&self, path: &Path) -> Option<GitEntry> {
        self.s
            .status
            .as_deref()?
            .entries
            .iter()
            .find(|e| e.path == path)
            .cloned()
    }

    fn review_indices(&self, kind: DiffKind) -> &[usize] {
        match kind {
            DiffKind::Staged => &self.s.status_cache.staged_indices,
            DiffKind::WorkingTree => &self.s.status_cache.working_indices,
        }
    }

    fn review_pos(&self, kind: DiffKind, path: &Path) -> Option<usize> {
        let st = self.s.status.as_deref()?;
        self.review_indices(kind)
            .iter()
            .position(|&i| st.entries.get(i).is_some_and(|e| e.path == path))
    }

    fn review_entries(&self, kind: DiffKind) -> Vec<GitEntry> {
        let Some(st) = self.s.status.as_deref() else {
            return Vec::new();
        };
        self.review_indices(kind)
            .iter()
            .filter_map(|&i| st.entries.get(i).cloned())
            .collect()
    }

    fn emit_diff(
        &mut self,
        file: ReviewFile,
        content: DiffContent,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        self.s.review_file = Some(file.clone());
        cx.emit(ProjectPanelEvent::OpenDiff {
            file,
            content,
            activate,
        });
    }

    /// Emits `Loading` immediately and spawns a cancellable background diff loader.
    pub(super) fn spawn_diff_load(
        &mut self,
        file: ReviewFile,
        activate: bool,
        work: impl FnOnce() -> Result<String, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.s.diff_generation += 1;
        let rev = self.s.diff_generation;
        self.emit_diff(file.clone(), DiffContent::Loading, activate, cx);
        spawn_bg(cx, work, move |v, res, cx| {
            if v.s.diff_generation != rev {
                return;
            }
            let content = match res {
                Ok(text) => DiffContent::Ready(text),
                Err(err) => DiffContent::Error(err),
            };
            cx.emit(ProjectPanelEvent::OpenDiff {
                file,
                content,
                activate: false,
            });
            cx.notify();
        });
    }

    fn open_entry(
        &mut self,
        entry: GitEntry,
        kind: DiffKind,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        let file = ReviewFile {
            path: entry.path.clone(),
            kind,
            position: self.review_pos(kind, &entry.path).unwrap_or(0),
            total: self.review_indices(kind).len(),
            marker: entry.marker(kind),
            commit: None,
        };
        let root = self.root.clone();
        self.spawn_diff_load(
            file,
            activate,
            move || {
                let diff = if entry.untracked {
                    project_git::untracked_diff(&root, &entry.path)
                } else {
                    project_git::file_diff(&root, &entry.path, kind)
                }
                .map_err(|e| e.to_string())?;
                Ok(append_truncation(
                    diff.text,
                    diff.truncated,
                    "\nDiff truncated: open the file to inspect the full change.\n",
                ))
            },
            cx,
        );
    }

    pub(super) fn navigate_review(
        &mut self,
        path: &Path,
        kind: DiffKind,
        direction: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.review_pos(kind, path) else {
            return;
        };
        let Some(&idx) = self
            .review_indices(kind)
            .get(pos.saturating_add_signed(direction as isize))
        else {
            return;
        };
        let Some(entry) = self.entry_at(idx) else {
            return;
        };
        self.s.collapsed.remove(&(kind, PathBuf::new()));
        for dir in entry.relative_path.ancestors().skip(1) {
            self.s.collapsed.remove(&(kind, dir.to_path_buf()));
        }
        self.rebuild_changes();
        self.s.selected = self
            .s
            .rows
            .iter()
            .position(|r| r.kind == kind && r.path == entry.relative_path)
            .unwrap_or(0);
        self.s.selection_visible = true;
        self.scroll.scroll_to_reveal_item(self.s.selected);
        self.open_entry(entry, kind, true, cx);
        cx.notify();
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        if let Some(status) = self.s.status.as_deref() {
            self.s.collapsed.extend(
                project_git::change_rows(status, &HashSet::new())
                    .into_iter()
                    .filter(|r| r.entry.is_none() && !r.path.as_os_str().is_empty())
                    .map(|r| (r.kind, r.path)),
            );
        }
        self.rebuild_changes();
        cx.notify();
    }

    fn rebuild_changes(&mut self) {
        let top_off = self.scroll.logical_scroll_top();
        let top_key = self
            .s
            .rows
            .get(top_off.item_ix)
            .map(|r| (r.kind, r.path.clone()));
        let sel_key = self
            .s
            .rows
            .get(self.s.selected)
            .map(|r| (r.kind, r.path.clone()));
        self.s.rows = self
            .s
            .status
            .as_deref()
            .map(|st| project_git::change_rows(st, &self.s.collapsed))
            .unwrap_or_default();
        self.scroll
            .splice(0..self.scroll.item_count(), self.s.rows.len());
        let find = |k, p: &Path| self.s.rows.iter().position(|r| r.kind == k && r.path == p);
        let top = top_key
            .and_then(|(k, p)| find(k, &p))
            .unwrap_or(top_off.item_ix.min(self.s.rows.len().saturating_sub(1)));
        self.scroll.scroll_to(gpui::ListOffset {
            item_ix: top,
            offset_in_item: top_off.offset_in_item,
        });
        self.s.selected = sel_key
            .and_then(|(kind, mut path)| {
                loop {
                    if let Some(i) = find(kind, &path) {
                        return Some(i);
                    }
                    if !path.pop() {
                        return find(kind, Path::new(""));
                    }
                }
            })
            .unwrap_or(self.s.selected.min(self.s.rows.len().saturating_sub(1)));
    }

    fn open_change(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.s.rows.get(index).cloned() else {
            return;
        };
        self.s.selected = index;
        if let Some(entry) = row.entry.and_then(|idx| self.entry_at(idx)) {
            self.open_entry(entry, row.kind, true, cx);
        } else {
            let key = (row.kind, row.path);
            if !self.s.collapsed.remove(&key) {
                self.s.collapsed.insert(key);
            }
            self.rebuild_changes();
        }
    }

    fn toggle_branch_picker(&mut self) {
        if !self.s.branch_picker.open && self.s.not_repository {
            return;
        }
        let open = !self.s.branch_picker.open;
        self.s.branch_picker.close();
        self.s.branch_picker.open = open;
        if open {
            self.s.branch_picker.selected = self
                .branch()
                .and_then(|b| self.s.branches.iter().position(|n| n == b))
                .unwrap_or(0);
            self.s
                .branch_picker
                .scroll
                .scroll_to_item(self.s.branch_picker.selected + 1);
        }
    }

    fn begin_create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy() || self.s.loading || self.s.not_repository {
            return;
        }
        self.s.branch_picker.creating = true;
        self.s.branch_picker.error = None;
        self.branch_input.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.s.branch_picker.creating = false;
        self.s.branch_picker.error = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn branch_picker_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(next) = step_list(
            Some(self.s.branch_picker.selected),
            self.s.branches.len() + 1,
            key,
        ) {
            self.s.branch_picker.selected = next;
            self.s
                .branch_picker
                .scroll
                .scroll_to_item(if next == 0 { 0 } else { next + 1 });
            return true;
        }
        match key {
            "enter" | "space" => {
                match self.s.branches.get(self.s.branch_picker.selected).cloned() {
                    Some(b) => self.choose_branch(b, window, cx),
                    None => self.begin_create_branch(window, cx),
                }
            }
            "escape" | "b" => self.s.branch_picker.close(),
            _ => return false,
        }
        true
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" && (self.s.pending_discard.is_some() || self.s.publish_picker) {
            self.s.pending_discard = None;
            self.s.publish_picker = false;
            window.focus(&self.focus);
            cx.stop_propagation();
            return cx.notify();
        }
        if self.s.branch_picker.open && self.s.branch_picker.creating && key == "escape" {
            self.cancel_create_branch(window, cx);
            return cx.stop_propagation();
        }
        if !self.focus.is_focused(window) {
            return;
        }
        if self.s.branch_picker.open
            && !self.s.branch_picker.creating
            && self.branch_picker_key(key, window, cx)
        {
            cx.stop_propagation();
            return cx.notify();
        }
        if self.history.visible {
            return self.history_key(event, window, cx);
        }
        if key == "escape" && self.s.selection_visible {
            self.s.selection_visible = false;
            cx.stop_propagation();
            return cx.notify();
        }
        let cur = self.s.selection_visible.then_some(self.s.selected);
        if let Some(next) = step_list(cur, self.s.rows.len(), key) {
            self.s.selected = next;
        } else {
            let active_row = self
                .s
                .selection_visible
                .then(|| self.s.rows.get(self.s.selected))
                .flatten();
            match (key, active_row) {
                ("f5", _) => {
                    self.refresh(cx);
                    cx.stop_propagation();
                    return;
                }
                ("b", _) if !self.git_busy() && !self.s.not_repository => {
                    self.toggle_branch_picker();
                    cx.stop_propagation();
                    return cx.notify();
                }
                ("enter" | "space", Some(_)) => self.open_change(self.s.selected, cx),
                ("left" | "right", Some(row))
                    if row.entry.is_none()
                        && self.s.collapsed.contains(&(row.kind, row.path.clone()))
                            == (key == "right") =>
                {
                    self.open_change(self.s.selected, cx);
                }
                ("left", Some(row)) => {
                    let d = row.depth;
                    if let Some(i) = (0..self.s.selected)
                        .rev()
                        .find(|&i| self.s.rows[i].depth < d)
                    {
                        self.s.selected = i;
                    }
                }
                ("right", Some(_)) => {
                    self.s.selected =
                        (self.s.selected + 1).min(self.s.rows.len().saturating_sub(1));
                }
                ("left" | "right", None) => {}
                _ => return,
            }
        }
        self.s.selection_visible = !self.s.rows.is_empty();
        self.scroll.scroll_to_reveal_item(self.s.selected);
        cx.stop_propagation();
        cx.notify();
    }
}

impl EventEmitter<ProjectPanelEvent> for GitPanel {}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_git_panel(window, cx)
    }
}

trait UiExt: Styled + Sized {
    fn row(self, gap: f32) -> Self {
        self.flex().items_center().gap(px(gap))
    }
    fn col(self, gap: f32) -> Self {
        self.flex().flex_col().gap(px(gap))
    }
    fn flex_min(self) -> Self {
        self.flex_1().min_w_0()
    }
    fn pane(self) -> Self {
        self.flex_1().min_h_0().min_w_0().flex().flex_col()
    }
    fn px_lr(self, l: f32, r: f32) -> Self {
        self.pl(px(l)).pr(px(r))
    }
    fn box_border(self, radius: f32, border: Rgba, bg: Rgba) -> Self {
        self.rounded(px(radius))
            .border_1()
            .border_color(border)
            .bg(bg)
    }
    fn detail_style(self) -> Self {
        self.text_size(px(chrome::DETAIL_TEXT_SIZE))
            .line_height(px(chrome::DETAIL_LINE_HEIGHT))
            .text_color(theme::ash())
    }
}
impl<T: Styled> UiExt for T {}

trait ClickExt: StatefulInteractiveElement + Sized {
    fn on_act<V: 'static>(
        self,
        enabled: bool,
        cx: &mut Context<V>,
        f: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        self.on_click_if(enabled, cx.listener(move |v, _, w, cx| f(v, w, cx)))
    }
    fn on_row_act<V: 'static>(
        self,
        enabled: bool,
        cx: &mut Context<V>,
        f: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        self.on_click_if(
            enabled,
            cx.listener(move |v, _, w, cx| {
                cx.stop_propagation();
                f(v, w, cx);
            }),
        )
    }
}
impl<E: StatefulInteractiveElement> ClickExt for E {}

fn spawn_bg<V: 'static, R: Send + 'static>(
    cx: &mut Context<V>,
    work: impl FnOnce() -> R + Send + 'static,
    apply: impl FnOnce(&mut V, R, &mut Context<V>) + 'static,
) {
    let task = cx.background_executor().spawn(async move { work() });
    cx.spawn(async move |view, cx| {
        let result = task.await;
        let _ = view.update(cx, |v, cx| apply(v, result, cx));
    })
    .detach();
}

fn wrap_row(gap: f32) -> Div {
    div().flex().flex_wrap().gap(px(gap))
}

fn row_wrap(height: f32, inset: f32, child: impl IntoElement) -> Div {
    div()
        .h(px(height))
        .w_full()
        .min_w_0()
        .px(px(inset))
        .child(child)
}

fn panel_shell(id: &'static str, focus: &FocusHandle) -> Stateful<Div> {
    div()
        .id(id)
        .pane()
        .track_focus(focus)
        .tab_index(0)
        .tab_group()
        .size_full()
        .overflow_hidden()
        .font_family(chrome::CHROME_FONT)
        .font_weight(FontWeight::NORMAL)
        .text_size(px(chrome::CHROME_TEXT_SIZE))
        .line_height(px(chrome::CHROME_LINE_HEIGHT))
        .text_color(theme::bone())
}

fn quiet_btn(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    controls::button(id, label, ButtonVariant::Quiet, 24.0, 6.0, enabled)
}

fn hdr_btn(
    id: &'static str,
    icon: &'static str,
    size: f32,
    tip: &'static str,
    on: bool,
) -> Stateful<Div> {
    icon_button(id, icon, size, 28.0, on).tooltip(text_tooltip(tip))
}

fn chevron_icon(expanded: bool) -> &'static str {
    if expanded {
        "icons/chevron-down.svg"
    } else {
        "icons/chevron-right.svg"
    }
}

fn section_divider() -> Div {
    div().flex_1().min_w(px(8.0)).h(px(1.0)).bg(theme::edge())
}

fn list_row_surface(
    id: impl Into<ElementId>,
    selected: bool,
    focused: bool,
    pl: f32,
    pr: f32,
    gap: f32,
) -> Stateful<Div> {
    let bg = match (selected, focused) {
        (true, true) => theme::selection(),
        (true, false) => theme::panel_hover(),
        (false, _) => rgba(0),
    };
    let border = if selected && focused {
        theme::focus()
    } else {
        rgba(0)
    };
    div()
        .id(id)
        .row(gap)
        .size_full()
        .min_w_0()
        .px_lr(pl, pr)
        .overflow_hidden()
        .box_border(ROW_RADIUS, border, bg)
        .when(!selected, |row| row.hover(|s| s.bg(theme::panel_hover())))
        .cursor_pointer()
}

fn message(text: impl Into<SharedString>) -> impl IntoElement {
    detail_text(text)
        .p(px(chrome::SIDEBAR_INSET))
        .whitespace_normal()
}

/// Inline failure notice with a single recovery action; it stays until acted on.
fn error_banner(msg: String, action: impl IntoElement) -> impl IntoElement {
    div()
        .mx(px(8.0))
        .my(px(6.0))
        .p(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_start()
        .gap(px(8.0))
        .box_border(chrome::CONTROL_RADIUS, theme::error(), theme::chrome())
        .child(icon_svg("icons/circle-x.svg", PANEL_ICON_SIZE, theme::error()).mt(px(2.0)))
        .child(
            detail_text(msg)
                .flex_min()
                .whitespace_normal()
                .text_color(theme::bone()),
        )
        .child(div().flex_shrink_0().child(action))
}

fn panel_icon(path: &'static str) -> impl IntoElement {
    icon_svg(path, PANEL_ICON_SIZE, theme::ash())
}

fn row_metadata(text: &'static str, selected: bool) -> impl IntoElement {
    detail_text(text)
        .flex_shrink_0()
        .font_family(theme::mono())
        .text_color(if selected {
            theme::bone()
        } else {
            theme::ash()
        })
}

fn project_icon(path: &Path, directory: bool, expanded: bool) -> impl IntoElement {
    // Catppuccin glyphs are multi-color; GPUI `svg()` tints an alpha mask.
    img(crate::assets::project_icon(path, directory, expanded))
        .size(px(16.0))
        .flex_shrink_0()
}

fn cancel_flag(slot: &mut Option<Arc<AtomicBool>>) {
    if let Some(cancel) = slot.take() {
        cancel.store(true, Ordering::Release);
    }
}

fn entry_dir(entry: &DirectoryEntry, root: &Path) -> PathBuf {
    if entry.is_dir {
        entry.path.clone()
    } else {
        entry.path.parent().unwrap_or(root).to_path_buf()
    }
}

fn is_git_ignored(root: &Path, ignored: &HashSet<PathBuf>, path: &Path) -> bool {
    !ignored.is_empty()
        && path
            .ancestors()
            .take_while(|p| p.starts_with(root) && *p != root)
            .any(|p| ignored.contains(p))
}

fn append_truncation(mut text: String, truncated: bool, note: &str) -> String {
    if truncated {
        text.push_str(note);
    }
    text
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn marker_meta(marker: &str) -> (Rgba, &'static str, u8) {
    match marker {
        "!" => (theme::error(), "conflicted", 4),
        "D" => (theme::error(), "deleted", 3),
        "R" => (theme::git_modified(), "renamed", 2),
        "M" => (theme::git_modified(), "modified", 2),
        "A" => (theme::git_added(), "added", 1),
        "U" => (theme::git_added(), "untracked", 1),
        _ => (theme::git_modified(), "changed", 0),
    }
}

fn git_marker(entry: &GitEntry) -> &'static str {
    match (
        entry.conflicted,
        entry.untracked,
        entry.index_status,
        entry.worktree_status,
    ) {
        (true, ..) => "!",
        (_, true, ..) => "U",
        (_, _, 'A', _) => "A",
        (_, _, 'D', _) | (_, _, _, 'D') => "D",
        (_, _, 'R', _) | (_, _, _, 'R') => "R",
        _ => "M",
    }
}

pub(super) fn filter_field(input: &Entity<InputState>, top: f32, bottom: f32) -> impl IntoElement {
    div()
        .debug_selector(|| "sidebar-filter".into())
        .mx(px(12.0))
        .mt(px(top))
        .mb(px(bottom))
        .h(px(32.0))
        .flex_shrink_0()
        .min_w_0()
        .child(
            Input::new(input)
                .h(px(32.0))
                .font_family(chrome::CHROME_FONT)
                .font_weight(FontWeight::NORMAL)
                .text_size(px(12.0))
                .cleanable(true)
                .prefix(icon_svg("icons/search.svg", 14.0, theme::ash())),
        )
}

fn split_filename(name: &str) -> (SharedString, Option<SharedString>) {
    match name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
        Some((stem, ext)) => (stem.to_owned().into(), Some(format!(".{ext}").into())),
        None => (name.to_owned().into(), None),
    }
}

fn render_filename(stem: SharedString, ext: Option<SharedString>) -> Div {
    div()
        .row(0.0)
        .flex_min()
        .child(div().min_w_0().truncate().child(stem))
        .children(ext.map(|ext| div().flex_shrink_0().child(ext)))
}

fn filename(path: &Path) -> Div {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let (stem, ext) = split_filename(&name);
    render_filename(stem, ext)
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::services::test_support::TestDir;

    fn make_entry(path: PathBuf, is_dir: bool) -> DirectoryEntry {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        DirectoryEntry {
            name,
            path,
            is_dir,
            is_symlink: false,
        }
    }

    #[gpui::test]
    async fn files_panel_selection_ctrl_unselect_escape_and_filter_pruning(
        cx: &mut TestAppContext,
    ) {
        let dir = TestDir::new("files-panel-ux");
        let folder = dir.join("folder");
        let file_a = dir.join("alpha.txt");
        let file_b = dir.join("beta.txt");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&file_a, "a").unwrap();
        std::fs::write(&file_b, "b").unwrap();

        cx.update(gpui_component::init);
        let root = dir.0.clone();
        let (panel, vcx) = cx.add_window_view(move |window, cx| {
            let term = cx.new(|cx| TerminalView::new(root.clone(), cx));
            FilesPanel::new(root, term.downgrade(), window, cx)
        });

        let rows_entries = vec![
            make_entry(folder.clone(), true),
            make_entry(file_a.clone(), false),
            make_entry(file_b.clone(), false),
        ];
        vcx.update_entity(&panel, |p, cx| {
            p.s.directories.insert(
                p.root.clone(),
                DirectoryState {
                    entries: rows_entries.clone(),
                    loading: false,
                    ..Default::default()
                },
            );
            p.rebuild_rows();
            p.select(0, false, false, 0);
            p.s.selection_visible = true;
            assert_eq!(p.destination(), folder);

            // Ctrl+Click unselecting the last marked item clears selection and restores root destination.
            p.select(0, true, false, 0);
            p.s.selection_visible = !p.s.marked.is_empty();
            assert!(p.s.marked.is_empty());
            assert!(!p.s.selection_visible);
            assert_eq!(p.destination(), p.root);

            // Filtering prunes marked items that are hidden by the filter.
            p.select(0, false, false, 0);
            p.select(1, true, false, 0);
            p.s.selection_visible = true;
            assert_eq!(p.s.marked.len(), 2);
            p.s.filter.query = "beta".into();
            p.s.filter.entries = vec![make_entry(file_b.clone(), false)];
            p.rebuild_rows();
            assert!(p.s.marked.is_empty());
            assert!(!p.s.selection_visible);

            // Restore unfiltered rows and select folder, then press Escape.
            p.s.filter = FilterState::default();
            p.rebuild_rows();
            p.select(0, false, false, 0);
            p.s.selection_visible = true;
            cx.notify();
        });

        vcx.update_window_entity(&panel, |p, w, cx| {
            w.focus(&p.focus);
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();

        vcx.read_entity(&panel, |p, _| {
            assert!(p.s.marked.is_empty());
            assert!(!p.s.selection_visible);
            assert_eq!(p.destination(), p.root);
        });

        // Verify FilesPanel is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        vcx.update(|w, _| w.focus_next());
        vcx.update_window_entity(&panel, |p, w, _| {
            assert!(p.focus.is_focused(w));
        });
    }

    #[gpui::test]
    async fn git_panel_clears_selection_on_escape_and_dismisses_notice_and_overlays(
        cx: &mut TestAppContext,
    ) {
        let dir = TestDir::new("git-panel-ux");
        cx.update(gpui_component::init);
        let root = dir.0.clone();
        let (panel, vcx) = cx.add_window_view(move |window, cx| {
            let term = cx.new(|cx| TerminalView::new(root.clone(), cx));
            GitPanel::new(root, term.downgrade(), window, cx)
        });

        vcx.update_window_entity(&panel, |p, w, cx| {
            p.s.selection_visible = true;
            p.s.publish_picker = true;
            p.s.notice = Some("Changes staged.".into());
            w.focus(&p.focus);
            cx.notify();
        });
        vcx.run_until_parked();

        // First Escape dismisses publish picker and preserves focus on GitPanel.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update_window_entity(&panel, |p, w, _| {
            assert!(!p.s.publish_picker);
            assert!(p.s.selection_visible);
            assert!(p.focus.is_focused(w));
        });

        // Second Escape clears row selection.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&panel, |p, _| {
            assert!(!p.s.selection_visible);
        });

        // Verify GitPanel is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        vcx.update(|w, _| w.focus_next());
        vcx.update_window_entity(&panel, |p, w, _| {
            assert!(p.focus.is_focused(w));
        });
    }
}
