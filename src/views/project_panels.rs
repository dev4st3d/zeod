//! Project-owned sidebar state. Directory and Git work runs on background tasks.

use super::terminal::TerminalView;
use crate::services::file_operations::{self, Operation};
use crate::views::controls::FocusVisible;
use gpui::{ClipboardItem, Entity, ExternalPaths, MouseButton, Subscription, Task, WeakEntity};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::PopupMenu;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};
mod file_actions;
mod git_history;
mod git_workflow;

use gpui::{
    Bounds, Context, EventEmitter, FocusHandle, FontWeight, IntoElement, KeyDownEvent, Pixels,
    Render, ScrollStrategy, SharedString, UniformListScrollHandle, Window, anchored, deferred, div,
    img, prelude::*, px, rgba, svg, uniform_list,
};

use super::controls::{check_mark, text_tooltip};
use crate::services::project_files::{self, DirectoryEntry, DirectoryListing};
use crate::services::project_git::{
    self, DiffContent, DiffKind, GitEntry, GitStatus, ReviewFile, workflow,
};
use crate::theme::{self, terminal_manager as chrome};

const FILE_ROW_HEIGHT: f32 = chrome::TREE_ROW_HEIGHT;
const GIT_ROW_HEIGHT: f32 = chrome::TREE_ROW_HEIGHT;
const ROW_RADIUS: f32 = 4.0;
const PANEL_ICON_SIZE: f32 = 14.0;
const IGNORED_ICON_OPACITY: f32 = 0.55;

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
}

struct FileBrowseState {
    expanded: HashSet<PathBuf>,
    selected: Option<PathBuf>,
    marked: HashSet<PathBuf>,
    scroll: UniformListScrollHandle,
}

pub(super) struct FilesPanel {
    root: PathBuf,
    directories: HashMap<PathBuf, DirectoryState>,
    expanded: HashSet<PathBuf>,
    rows: Vec<FileRow>,
    selected: usize,
    selection_visible: bool,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    git_markers: HashMap<PathBuf, &'static str>,
    git_ignored: HashSet<PathBuf>,
    marked: HashSet<PathBuf>,
    anchor: usize,
    terminal: WeakEntity<TerminalView>,
    operation: Option<Arc<AtomicBool>>,
    operation_error: Option<String>,
    edit: Option<file_actions::NameEdit>,
    watcher: Option<notify::RecommendedWatcher>,
    watch_task: Option<Task<()>>,
    watching: bool,
    hide_hidden: bool,
    root_collapsed: bool,
    filter_input: Entity<InputState>,
    query: String,
    filter_loading: bool,
    filter_generation: u64,
    filter_debounce: Option<Task<()>>,
    filter_cancel: Option<Arc<AtomicBool>>,
    filtered_entries: Vec<DirectoryEntry>,
    filter_truncated: bool,
    browse_state: Option<FileBrowseState>,
    pending_select: Option<PathBuf>,
    _filter_subscription: Subscription,
    context_menu: Option<(Entity<PopupMenu>, gpui::Point<gpui::Pixels>, Subscription)>,
}

impl FilesPanel {
    pub(super) fn new(
        root: PathBuf,
        terminal: WeakEntity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files…"));
        let subscription = cx.subscribe(&filter_input, |view, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.set_filter(input.read(cx).value().to_string(), cx);
            }
        });
        Self {
            root,
            directories: HashMap::new(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: 0,
            selection_visible: false,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            git_markers: HashMap::new(),
            git_ignored: HashSet::new(),
            marked: HashSet::new(),
            anchor: 0,
            terminal,
            operation: None,
            operation_error: None,
            edit: None,
            watcher: None,
            watch_task: None,
            watching: false,
            hide_hidden: false,
            root_collapsed: false,
            filter_input,
            query: String::new(),
            filter_loading: false,
            filter_generation: 0,
            filter_debounce: None,
            filter_cancel: None,
            filtered_entries: Vec::new(),
            filter_truncated: false,
            browse_state: None,
            pending_select: None,
            _filter_subscription: subscription,
            context_menu: None,
        }
    }

    pub(super) fn activate(&mut self, cx: &mut Context<Self>) {
        self.start_watching(cx);
        if !self.directories.contains_key(&self.root) {
            self.load(self.root.clone(), cx);
        }
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(cx);
        self.selection_visible = true;
        if self.marked.is_empty() {
            self.select(self.selected, false, false, self.selected);
        }
        window.focus(&self.focus);
        cx.notify();
    }

    fn set_filter(&mut self, query: String, cx: &mut Context<Self>) {
        let query = query.trim().to_owned();
        if self.query == query {
            return;
        }
        if self.query.is_empty() && !query.is_empty() {
            self.root_collapsed = false;
            self.browse_state = Some(FileBrowseState {
                expanded: self.expanded.clone(),
                selected: self
                    .rows
                    .get(self.selected)
                    .map(|row| row.entry.path.clone()),
                marked: self.marked.clone(),
                scroll: self.scroll.clone(),
            });
            self.scroll = UniformListScrollHandle::new();
        }
        self.query = query;
        self.filter_generation += 1;
        self.filter_debounce = None;
        if let Some(cancel) = self.filter_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        if self.query.is_empty() {
            self.filter_loading = false;
            self.filter_truncated = false;
            self.filtered_entries.clear();
            if let Some(state) = self.browse_state.take() {
                self.expanded = state.expanded;
                self.scroll = state.scroll;
                self.rebuild_rows();
                self.marked = state.marked;
                self.selected = state
                    .selected
                    .and_then(|path| self.rows.iter().position(|row| row.entry.path == path))
                    .unwrap_or(0);
            } else {
                self.rebuild_rows();
            }
        } else {
            self.filter_loading = true;
            let generation = self.filter_generation;
            self.filter_debounce = Some(cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let _ = view.update(cx, |view, cx| {
                    if view.filter_generation == generation && !view.query.is_empty() {
                        view.search_files(cx);
                    }
                });
            }));
        }
        cx.notify();
    }

    fn search_files(&mut self, cx: &mut Context<Self>) {
        self.filter_generation += 1;
        let generation = self.filter_generation;
        if let Some(cancel) = self.filter_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.filter_cancel = Some(cancel.clone());
        self.filter_loading = true;
        let root = self.root.clone();
        let query = self.query.clone();
        let task = cx
            .background_executor()
            .spawn(async move { project_files::filter_files(&root, &query, &cancel) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if generation != view.filter_generation {
                    return;
                }
                view.filter_loading = false;
                match result {
                    Ok(listing) => {
                        view.expanded.extend(
                            listing
                                .entries
                                .iter()
                                .filter(|entry| entry.is_dir)
                                .map(|entry| entry.path.clone()),
                        );
                        view.filtered_entries = listing.entries;
                        view.filter_truncated = listing.truncated;
                        view.rebuild_rows();
                    }
                    Err(error) => view.operation_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            self.filter_debounce = None;
            self.search_files(cx);
            return;
        }
        self.load(self.root.clone(), cx);
        for directory in self.expanded.clone() {
            self.load(directory, cx);
        }
    }

    pub(super) fn clear_git_status(&mut self, cx: &mut Context<Self>) {
        if self.git_markers.is_empty() && self.git_ignored.is_empty() {
            return;
        }
        self.git_markers.clear();
        self.git_ignored.clear();
        cx.notify();
    }

    pub(super) fn set_git_status(&mut self, status: &GitStatus, cx: &mut Context<Self>) {
        self.git_markers.clear();
        for entry in &status.entries {
            let marker = git_marker(entry);
            self.git_markers.insert(entry.path.clone(), marker);
            let mut parent = entry.path.parent();
            while let Some(path) = parent {
                if path == self.root || !path.starts_with(&self.root) {
                    break;
                }
                self.git_markers
                    .entry(path.to_path_buf())
                    .and_modify(|existing| {
                        if marker_priority(marker) > marker_priority(existing) {
                            *existing = marker;
                        }
                    })
                    .or_insert(marker);
                parent = path.parent();
            }
        }
        self.git_ignored = status.ignored.iter().cloned().collect();
        cx.notify();
    }

    fn is_git_ignored(&self, path: &Path) -> bool {
        // Git reports wholly ignored directories once, so descendants inherit it.
        path.ancestors()
            .take_while(|path| path.starts_with(&self.root) && *path != self.root)
            .any(|path| self.git_ignored.contains(path))
    }

    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let state = self.directories.entry(path.clone()).or_default();
        state.generation += 1;
        let generation = state.generation;
        state.loading = true;
        state.error = None;
        let root = self.root.clone();
        let directory = path.clone();
        let work = cx
            .background_executor()
            .spawn(async move { project_files::list_directory(&root, &directory) });
        cx.spawn(async move |view, cx| {
            let result = work.await;
            let _ = view.update(cx, |view, cx| {
                let Some(state) = view.directories.get_mut(&path) else {
                    return;
                };
                if state.generation != generation {
                    return;
                }
                state.loading = false;
                match result {
                    Ok(DirectoryListing { entries, truncated }) => {
                        state.entries = entries;
                        state.truncated = truncated;
                    }
                    Err(error) => state.error = Some(error.to_string()),
                }
                view.rebuild_rows();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        if !self.query.is_empty() {
            let selected = self
                .rows
                .get(self.selected)
                .map(|row| row.entry.path.clone());
            let filtered_dirs: HashSet<&Path> = self
                .filtered_entries
                .iter()
                .filter(|entry| entry.is_dir)
                .map(|entry| entry.path.as_path())
                .collect();
            self.rows = self
                .filtered_entries
                .iter()
                .filter(|entry| {
                    !self.hide_hidden
                        || !entry
                            .path
                            .strip_prefix(&self.root)
                            .unwrap_or(&entry.path)
                            .components()
                            .any(|p| p.as_os_str().to_string_lossy().starts_with('.'))
                })
                .filter(|entry| {
                    let mut parent = entry.path.parent();
                    while let Some(path) = parent {
                        if path == self.root {
                            break;
                        }
                        if !self.expanded.contains(path) && filtered_dirs.contains(path) {
                            return false;
                        }
                        parent = path.parent();
                    }
                    true
                })
                .map(|entry| FileRow {
                    entry: entry.clone(),
                    depth: entry
                        .path
                        .strip_prefix(&self.root)
                        .unwrap_or(&entry.path)
                        .components()
                        .count()
                        .saturating_sub(1),
                    recovery: false,
                })
                .collect();
            self.selected = selected
                .and_then(|path| self.rows.iter().position(|row| row.entry.path == path))
                .unwrap_or(0);
            return;
        }
        fn append(
            path: &PathBuf,
            depth: usize,
            directories: &HashMap<PathBuf, DirectoryState>,
            expanded: &HashSet<PathBuf>,
            rows: &mut Vec<FileRow>,
        ) {
            let Some(directory) = directories.get(path) else {
                return;
            };
            for entry in &directory.entries {
                rows.push(FileRow {
                    entry: entry.clone(),
                    depth,
                    recovery: false,
                });
                if entry.is_dir
                    && expanded.contains(&entry.path)
                    && directories
                        .get(&entry.path)
                        .is_some_and(|state| state.error.is_some())
                {
                    rows.push(FileRow {
                        entry: entry.clone(),
                        depth: depth + 1,
                        recovery: true,
                    });
                }
                if entry.is_dir && !entry.is_symlink && expanded.contains(&entry.path) {
                    append(&entry.path, depth + 1, directories, expanded, rows);
                }
            }
        }
        let selected_path = self
            .rows
            .get(self.selected)
            .map(|row| row.entry.path.clone());
        self.rows.clear();
        append(
            &self.root,
            0,
            &self.directories,
            &self.expanded,
            &mut self.rows,
        );
        if self.hide_hidden {
            self.rows.retain(|row| {
                !row.entry
                    .path
                    .strip_prefix(&self.root)
                    .unwrap_or(&row.entry.path)
                    .components()
                    .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
            });
        }
        let visible_paths: HashSet<&Path> = self
            .rows
            .iter()
            .map(|row| row.entry.path.as_path())
            .collect();
        self.marked
            .retain(|path| visible_paths.contains(path.as_path()));
        if let Some(target) = self.pending_select.as_ref()
            && let Some(index) = self.rows.iter().position(|row| &row.entry.path == target)
        {
            self.pending_select = None;
            self.select(index, false, false, index);
            self.selection_visible = true;
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            return;
        }
        self.selected = selected_path
            .and_then(|path| self.rows.iter().position(|row| row.entry.path == path))
            .unwrap_or(self.selected.min(self.rows.len().saturating_sub(1)));
        if self.selection_visible && self.marked.is_empty() {
            self.select(self.selected, false, false, self.selected);
        }
    }

    fn open_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.selected = index;
        if row.recovery {
            self.load(row.entry.path, cx);
            return;
        }
        if row.entry.is_dir {
            if row.entry.is_symlink {
                return;
            }
            if !self.expanded.remove(&row.entry.path) {
                self.expanded.insert(row.entry.path.clone());
                if !self.directories.contains_key(&row.entry.path) {
                    self.load(row.entry.path, cx);
                }
            }
            self.rebuild_rows();
        } else {
            cx.emit(ProjectPanelEvent::OpenFile(row.entry.path));
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        if self.root_collapsed {
            match event.keystroke.key.as_str() {
                "right" | "enter" | "space" | "down" => {
                    self.root_collapsed = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "f5" => {
                    self.refresh(cx);
                    cx.stop_propagation();
                    return;
                }
                "escape" => {
                    self.edit = None;
                    self.operation_error = None;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            }
        }
        if self.file_shortcut(event, window, cx) {
            return;
        }
        let previous = self.selected;
        match event.keystroke.key.as_str() {
            "f5" => self.refresh(cx),
            "up" => self.selected = self.selected.saturating_sub(1),
            "down" => self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1)),
            "home" => self.selected = 0,
            "end" => self.selected = self.rows.len().saturating_sub(1),
            "enter" | "space" => self.open_row(self.selected, cx),
            "right" => {
                if let Some(row) = self.rows.get(self.selected) {
                    if row.entry.is_dir && !self.expanded.contains(&row.entry.path) {
                        self.open_row(self.selected, cx);
                    } else if row.entry.is_dir {
                        self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1));
                    }
                }
            }
            "left" => {
                if let Some(row) = self.rows.get(self.selected) {
                    if self.expanded.contains(&row.entry.path) {
                        self.open_row(self.selected, cx);
                    } else if let Some(parent) = row.entry.path.parent()
                        && let Some(index) =
                            self.rows.iter().position(|row| row.entry.path == parent)
                    {
                        self.selected = index;
                    }
                }
            }
            _ => return,
        }
        self.select(
            self.selected,
            false,
            event.keystroke.modifiers.shift,
            previous,
        );
        self.selection_visible = true;
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.stop_propagation();
        cx.notify();
    }

    fn row(
        &self,
        index: usize,
        focused: bool,
        marked_drag: Option<&Arc<Vec<PathBuf>>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = &self.rows[index];
        if row.recovery {
            let path = row.entry.path.clone();
            return div()
                .h(px(FILE_ROW_HEIGHT))
                .pl(px(24.0 + row.depth as f32 * chrome::TREE_INDENT))
                .pr(px(8.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(theme::error())
                        .child("Folder unavailable"),
                )
                .child(file_actions::control(
                    "Retry",
                    cx.listener(move |view, _, _, cx| view.load(path.clone(), cx)),
                ))
                .into_any_element();
        }
        let path = row.entry.path.to_string_lossy().into_owned();
        let git_marker = self.git_markers.get(&row.entry.path).copied();
        let ignored = git_marker.is_none() && self.is_git_ignored(&row.entry.path);
        let tooltip = match git_marker {
            Some(marker) => format!("{path} · {}", git_status_label(marker)),
            None if ignored => format!("{path} · ignored"),
            None => path,
        };
        let loading = self
            .directories
            .get(&row.entry.path)
            .is_some_and(|state| state.loading);
        let expanded = self.expanded.contains(&row.entry.path);
        let selected = self.marked.contains(&row.entry.path)
            || ((self.selection_visible || focused) && index == self.selected);
        let text_color = match git_marker {
            Some(marker) => marker_color(marker),
            None if ignored && selected => theme::ash(),
            None if ignored => theme::git_ignored(),
            None => theme::bone(),
        };
        let drag = file_actions::FileDrag {
            paths: if self.marked.contains(&row.entry.path) {
                marked_drag
                    .cloned()
                    .unwrap_or_else(|| Arc::new(vec![row.entry.path.clone()]))
            } else {
                Arc::new(vec![row.entry.path.clone()])
            },
        };
        let destination = if row.entry.is_dir {
            row.entry.path.clone()
        } else {
            row.entry.path.parent().unwrap_or(&self.root).to_path_buf()
        };
        let external_destination = destination.clone();
        let hover_destination = destination.clone();
        div()
            .h(px(FILE_ROW_HEIGHT))
            .w_full()
            .px(px(chrome::COMPACT_GAP))
            .child(
                div()
                    .id(("file-row", index))
                    .debug_selector(move || format!("explorer-row-{index}"))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            view.open_context_menu(index, event.position, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .size_full()
                    .min_w_0()
                    .overflow_hidden()
                    .pl(px(
                        chrome::SMALL_GAP + row.depth as f32 * chrome::TREE_INDENT
                    ))
                    .pr(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(chrome::SMALL_GAP))
                    .font_family(chrome::CHROME_FONT)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(chrome::CHROME_TEXT_SIZE))
                    .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                    .text_color(text_color)
                    .rounded(px(ROW_RADIUS))
                    .border_1()
                    .border_color(if focused && selected {
                        theme::focus()
                    } else {
                        rgba(0)
                    })
                    .cursor_pointer()
                    .bg(if selected && !focused {
                        theme::panel_hover()
                    } else if selected {
                        theme::selection()
                    } else {
                        theme::floor()
                    })
                    .hover(move |style| {
                        style.bg(if selected {
                            theme::selection()
                        } else {
                            theme::panel_hover()
                        })
                    })
                    .tooltip(text_tooltip(tooltip))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            window.focus(&view.focus);
                            if event.modifiers.control
                                || event.modifiers.shift
                                || view
                                    .rows
                                    .get(index)
                                    .is_none_or(|row| !view.marked.contains(&row.entry.path))
                            {
                                view.select(
                                    index,
                                    event.modifiers.control,
                                    event.modifiers.shift,
                                    view.selected,
                                );
                            }
                            view.selection_visible = true;
                            cx.notify();
                        }),
                    )
                    .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                        if !event.modifiers().control && !event.modifiers().shift {
                            view.select(index, false, false, index);
                            let directory =
                                view.rows.get(index).is_some_and(|row| row.entry.is_dir);
                            if directory || event.click_count() == 2 {
                                view.open_row(index, cx);
                            }
                        }
                        cx.notify();
                    }))
                    .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
                    .drag_over::<file_actions::FileDrag>(move |style, drag, window, _| {
                        if file_actions::accepts_drop(
                            &drag.paths,
                            &hover_destination,
                            !window.modifiers().control,
                        ) {
                            style.bg(theme::selection())
                        } else {
                            style
                        }
                    })
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::selection()))
                    .on_drop(
                        cx.listener(move |view, drag: &file_actions::FileDrag, window, cx| {
                            cx.stop_propagation();
                            let cut = !window.modifiers().control;
                            if !file_actions::accepts_drop(&drag.paths, &destination, cut) {
                                return;
                            }
                            view.perform(
                                Operation::Transfer {
                                    paths: (*drag.paths).clone(),
                                    destination: destination.clone(),
                                    cut,
                                },
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_drop(cx.listener(move |view, drag: &ExternalPaths, window, cx| {
                        view.perform(
                            Operation::Transfer {
                                paths: drag.paths().to_vec(),
                                destination: external_destination.clone(),
                                cut: false,
                            },
                            window,
                            cx,
                        );
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .w(px(12.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .when(row.entry.is_dir, |icon| {
                                icon.child(panel_icon(if expanded {
                                    "icons/chevron-down.svg"
                                } else {
                                    "icons/chevron-right.svg"
                                }))
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .when(ignored, |icon| icon.opacity(IGNORED_ICON_OPACITY))
                            .child(project_icon(&row.entry.path, row.entry.is_dir, expanded)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(filename(&row.entry.path)),
                    )
                    .when(row.entry.is_symlink, |item| {
                        item.child(row_metadata("link", selected))
                    })
                    .when(loading, |item| {
                        item.child(row_metadata("Refreshing…", selected))
                    }),
            )
            .into_any_element()
    }
}

impl EventEmitter<ProjectPanelEvent> for FilesPanel {}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.directories.get(&self.root);
        let loading = status.is_none_or(|state| state.loading);
        let error = status.and_then(|state| state.error.clone());
        let truncated = self.directories.values().any(|state| state.truncated);
        let root_for_drop = self.root.clone();
        div()
            .id("files-panel")
            .track_focus(&self.focus)
            .tab_index(0)
            .tab_group()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .font_family(chrome::CHROME_FONT)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(chrome::CHROME_TEXT_SIZE))
            .line_height(px(chrome::CHROME_LINE_HEIGHT))
            .text_color(theme::bone())
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => {
                                if !view.query.is_empty() {
                                    view.filter_input.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                    });
                                }
                                window.focus(&view.focus);
                                cx.stop_propagation();
                            }
                            "down" if !view.rows.is_empty() => {
                                view.selection_visible = true;
                                view.select(0, false, false, 0);
                                window.focus(&view.focus);
                                cx.stop_propagation();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }))
                    .child(filter_field(&self.filter_input, 12.0, 8.0)),
            )
            .when_some(self.edit.as_ref(), |panel, edit| {
                panel.child(edit.render(
                    &self.root,
                    self.operation.is_some(),
                    self.operation_error.as_deref(),
                    cx,
                ))
            })
            .child(
                div()
                    .id("project-root")
                    .group("project-root")
                    .tab_index(0)
                    .mx(px(chrome::COMPACT_GAP))
                    .pl(px(chrome::COMPACT_GAP))
                    .pr(px(4.0))
                    .rounded(px(ROW_RADIUS))
                    .border_1()
                    .border_color(rgba(0))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::panel_hover()))
                    .focus_visible(|style| style.border_color(theme::focus()))
                    .drag_over::<file_actions::FileDrag>(move |style, drag, window, _| {
                        if file_actions::accepts_drop(
                            &drag.paths,
                            &root_for_drop,
                            !window.modifiers().control,
                        ) {
                            style.bg(theme::selection())
                        } else {
                            style
                        }
                    })
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::selection()))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.root_collapsed = !view.root_collapsed;
                        window.focus(&view.focus);
                        cx.notify();
                    }))
                    .on_drop(
                        cx.listener(|view, drag: &file_actions::FileDrag, window, cx| {
                            cx.stop_propagation();
                            let cut = !window.modifiers().control;
                            if !file_actions::accepts_drop(&drag.paths, &view.root, cut) {
                                return;
                            }
                            view.perform(
                                Operation::Transfer {
                                    paths: (*drag.paths).clone(),
                                    destination: view.root.clone(),
                                    cut,
                                },
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_drop(cx.listener(|view, drag: &ExternalPaths, window, cx| {
                        view.perform(
                            Operation::Transfer {
                                paths: drag.paths().to_vec(),
                                destination: view.root.clone(),
                                cut: false,
                            },
                            window,
                            cx,
                        );
                        cx.stop_propagation();
                    }))
                    .h(px(34.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(chrome::SMALL_GAP))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::bone())
                    .child(
                        svg()
                            .path(if self.root_collapsed {
                                "icons/chevron-right.svg"
                            } else {
                                "icons/chevron-down.svg"
                            })
                            .size(px(PANEL_ICON_SIZE))
                            .flex_shrink_0()
                            .text_color(theme::ash())
                            .group_hover("project-root", |style| style.text_color(theme::bone())),
                    )
                    .child(
                        div().flex_1().min_w_0().truncate().child(
                            self.root
                                .file_name()
                                .unwrap_or(self.root.as_os_str())
                                .to_string_lossy()
                                .into_owned(),
                        ),
                    )
                    .when(loading, |root| root.child(row_metadata("Refreshing…", false)))
                    .child(self.toolbar(cx)),
            )
            .child(
                uniform_list(
                    "file-tree",
                    if self.root_collapsed { 0 } else { self.rows.len() },
                    cx.processor(|view, range: std::ops::Range<usize>, window, cx| {
                        let focused = view.focus.is_focused(window);
                        let marked_drag =
                            (!view.marked.is_empty()).then(|| Arc::new(view.selected_paths()));
                        range
                            .map(|index| {
                                view.row(index, focused, marked_drag.as_ref(), cx)
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .pt(px(4.0))
                .track_scroll(self.scroll.clone())
                .flex_1()
                .min_h_0(),
            )
            .when(self.rows.is_empty() && error.is_none(), |panel| {
                panel.child(message(if self.filter_loading {
                    "Filtering files…".to_owned()
                } else if loading {
                    "Loading files…".to_owned()
                } else if !self.query.is_empty() {
                    format!(
                        "No files match “{}”. Try another name or clear the filter.",
                        self.query
                    )
                } else {
                    "This folder is empty.".to_owned()
                }))
            })
            .when(!self.rows.is_empty() && self.filter_loading, |panel| {
                panel.child(message("Filtering files…"))
            })
            .when(self.filter_truncated && !self.query.is_empty(), |panel| {
                panel.child(message(
                    "Search limit reached or a folder was unavailable. Refine the filter to narrow the results.",
                ))
            })
            .when(
                !self.query.is_empty() && self.rows.is_empty() && !self.filter_loading,
                |panel| {
                    panel.child(file_actions::control(
                        "Clear filter",
                        cx.listener(|view, _, window, cx| {
                            view.filter_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }),
                    ))
                },
            )
            .when_some(error, |panel, error| {
                panel.child(error_banner(
                    error,
                    file_actions::control("Retry", cx.listener(|view, _, _, cx| view.load(view.root.clone(), cx))),
                ))
            })
            .when_some(self.operation_error.clone().filter(|_| self.edit.is_none()), |panel, error| {
                panel.child(error_banner(
                    error,
                    file_actions::control("Dismiss", cx.listener(|view, _, window, cx| {
                        view.operation_error = None;
                        window.focus(&view.focus);
                        cx.notify();
                    })),
                ))
            })
            .when(truncated, |panel| {
                panel.child(message("Large folder: showing the first 2,000 entries."))
            })
            .when_some(self.context_menu.as_ref(), |panel, (menu, position, _)| {
                panel.child(
                    gpui::deferred(
                        gpui::anchored()
                            .position(*position)
                            .snap_to_window_with_margin(px(8.0))
                            .child(
                                div()
                                    .id("explorer-context-menu")
                                    .debug_selector(|| "explorer-context-menu".into())
                                    .child(menu.clone()),
                            ),
                    )
                    .with_priority(1),
                )
            })
    }
}

pub(super) struct GitPanel {
    root: PathBuf,
    commit_input: Entity<InputState>,
    _commit_subscription: Subscription,
    repository: Option<workflow::Repository>,
    operation: Option<&'static str>,
    operation_error: Option<String>,
    notice: Option<String>,
    pending_discard: Option<workflow::DiscardPlan>,
    publish_picker: bool,
    history: git_workflow::HistoryState,
    review_file: Option<ReviewFile>,
    refresh_review: bool,
    terminal: WeakEntity<TerminalView>,
    rows: Vec<project_git::ChangeRow>,
    collapsed: HashSet<(DiffKind, PathBuf)>,
    branches: Vec<String>,
    branch_picker: bool,
    branch_selected: usize,
    branch_scroll: gpui::ScrollHandle,
    branch_bounds: Option<Bounds<Pixels>>,
    branch_creating: bool,
    branch_input: Entity<InputState>,
    branch_error: Option<String>,
    _branch_subscription: Subscription,
    switching: bool,
    status: Option<GitStatus>,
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
    focus: FocusHandle,
    scroll: gpui::ListState,
}

impl GitPanel {
    pub(super) fn status(&self) -> Option<&GitStatus> {
        self.status.as_ref()
    }

    pub(super) fn status_revision(&self) -> u64 {
        self.status_revision
    }

    pub(super) fn branch(&self) -> Option<&str> {
        self.status.as_ref().map(|status| status.branch.as_str())
    }

    pub(super) fn change_count(&self) -> Option<usize> {
        self.status.as_ref().map(|status| status.entries.len())
    }

    /// Commits ahead of and behind the upstream, when the branch tracks one.
    pub(super) fn sync_counts(&self) -> Option<(usize, usize)> {
        let repository = self.repository.as_ref()?;
        repository.upstream.as_ref()?;
        Some((
            repository.ahead.unwrap_or(0),
            repository.behind.unwrap_or(0),
        ))
    }

    pub(super) fn new(
        root: PathBuf,
        terminal: WeakEntity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(2)
                .placeholder("Commit message")
        });
        let subscription = cx.subscribe_in(
            &commit_input,
            window,
            |view, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { secondary: true }) {
                    view.commit_staged(window, cx);
                }
                cx.notify();
            },
        );
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("New branch name…"));
        let branch_subscription = cx.subscribe_in(
            &branch_input,
            window,
            |view, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => view.submit_create_branch(window, cx),
                InputEvent::Change if view.branch_error.is_some() => {
                    view.branch_error = None;
                    cx.notify();
                }
                _ => {}
            },
        );
        Self {
            root,
            commit_input,
            _commit_subscription: subscription,
            repository: None,
            operation: None,
            operation_error: None,
            notice: None,
            pending_discard: None,
            publish_picker: false,
            history: git_workflow::HistoryState::new(),
            review_file: None,
            refresh_review: false,
            terminal,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            branches: Vec::new(),
            branch_picker: false,
            branch_selected: 0,
            branch_scroll: gpui::ScrollHandle::new(),
            branch_bounds: None,
            branch_creating: false,
            branch_input,
            branch_error: None,
            _branch_subscription: branch_subscription,
            switching: false,
            status: None,
            status_revision: 0,
            loading: false,
            refresh_pending: false,
            generation: 0,
            diff_generation: 0,
            error: None,
            not_repository: false,
            selected: 0,
            selection_visible: false,
            focus: cx.focus_handle(),
            scroll: gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.0)),
        }
    }

    pub(super) fn activate(&mut self, cx: &mut Context<Self>) {
        if self.status.is_none() && !self.loading {
            self.refresh(cx);
        }
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(cx);
        self.selection_visible = true;
        window.focus(&self.focus);
        cx.notify();
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.operation.is_some() {
            self.refresh_pending = true;
            return;
        }
        self.refresh_pending = false;
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.error = None;
        let root = self.root.clone();
        let task = cx
            .background_executor()
            .spawn(async move { project_git::read_panel_snapshot(&root) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.loading = false;
                match result {
                    Ok((status, branches, repository)) => {
                        view.not_repository = false;
                        let changed = view.repository.as_ref().is_none_or(|old| {
                            old.head != repository.head
                                || old.upstream != repository.upstream
                                || old.ahead != repository.ahead
                                || old.behind != repository.behind
                        });
                        if view.status.as_ref() != Some(&status) {
                            view.status_revision += 1;
                        }
                        view.branches = branches;
                        view.repository = Some(repository);
                        view.status = Some(status);
                        view.rebuild_changes();
                        let reload_history = view.history.reload_after_refresh;
                        view.history.reload_after_refresh = false;
                        if view.history.visible
                            && (changed || view.history.anchor.is_none() || reload_history)
                        {
                            view.load_history(false, cx);
                        }
                        if view.refresh_review {
                            view.refresh_review = false;
                            view.refresh_active_review(cx);
                        }
                    }
                    Err((missing, error)) => {
                        view.not_repository = missing;
                        view.history.reload_after_refresh = false;
                        if missing {
                            // A removed `.git` must not leave stale branch or change state behind.
                            view.repository = None;
                            if view.status.take().is_some() {
                                view.status_revision += 1;
                            }
                            view.branches.clear();
                            view.rebuild_changes();
                        }
                        view.error = Some(error);
                    }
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

    fn open_entry(
        &mut self,
        entry: GitEntry,
        kind: DiffKind,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        self.diff_generation += 1;
        let generation = self.diff_generation;
        let path = entry.path.clone();
        let visible = self.review_entries(kind);
        let position = visible
            .iter()
            .position(|candidate| candidate.path == path)
            .unwrap_or(0);
        let file = ReviewFile {
            path,
            kind,
            position,
            total: visible.len(),
            marker: entry.marker(kind),
            commit: None,
        };
        self.review_file = Some(file.clone());
        cx.emit(ProjectPanelEvent::OpenDiff {
            file: file.clone(),
            content: DiffContent::Loading,
            activate,
        });
        let root = self.root.clone();
        let task = cx.background_executor().spawn(async move {
            let diff = if entry.untracked {
                project_git::untracked_diff(&root, &entry.path)?
            } else {
                project_git::file_diff(&root, &entry.path, kind)?
            };
            let mut text = diff.text;
            if diff.truncated {
                text.push_str("\nDiff truncated: open the file to inspect the full change.\n");
            }
            Ok::<_, project_git::GitError>(text)
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.diff_generation != generation {
                    return;
                }
                let content = match result {
                    Ok(text) => DiffContent::Ready(text),
                    Err(error) => DiffContent::Error(error.to_string()),
                };
                cx.emit(ProjectPanelEvent::OpenDiff {
                    file,
                    content,
                    activate: false,
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn review_entries(&self, kind: DiffKind) -> Vec<GitEntry> {
        self.status
            .as_ref()
            .map(|status| {
                project_git::change_rows(status, &HashSet::new())
                    .iter()
                    .filter(|row| row.kind == kind)
                    .filter_map(|row| row.entry.map(|index| status.entries[index].clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn navigate_review(
        &mut self,
        path: &std::path::Path,
        kind: DiffKind,
        direction: i32,
        cx: &mut Context<Self>,
    ) {
        let entries = self.review_entries(kind);
        let Some(position) = entries.iter().position(|entry| entry.path == path) else {
            return;
        };
        let next = position.saturating_add_signed(direction as isize);
        let Some(entry) = entries.get(next).cloned() else {
            return;
        };
        let mut parent = entry.relative_path.parent();
        self.collapsed.remove(&(kind, PathBuf::new()));
        while let Some(path) = parent {
            self.collapsed.remove(&(kind, path.to_path_buf()));
            parent = path.parent();
        }
        self.rebuild_changes();
        self.selected = self
            .rows
            .iter()
            .position(|row| row.kind == kind && row.path == entry.relative_path)
            .unwrap_or(0);
        self.selection_visible = true;
        self.scroll.scroll_to_reveal_item(self.selected);
        self.open_entry(entry, kind, true, cx);
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        if let Some(status) = &self.status {
            for row in project_git::change_rows(status, &HashSet::new()) {
                if row.entry.is_none() && !row.path.as_os_str().is_empty() {
                    self.collapsed.insert((row.kind, row.path));
                }
            }
        }
        self.rebuild_changes();
        cx.notify();
    }

    fn rebuild_changes(&mut self) {
        let scroll_top = self.scroll.logical_scroll_top();
        let top_key = self
            .rows
            .get(scroll_top.item_ix)
            .map(|row| (row.kind, row.path.clone()));
        let selected = self
            .rows
            .get(self.selected)
            .map(|row| (row.kind, row.path.clone()));
        self.rows = self
            .status
            .as_ref()
            .map(|status| project_git::change_rows(status, &self.collapsed))
            .unwrap_or_default();
        self.scroll
            .splice(0..self.scroll.item_count(), self.rows.len());
        let top = top_key
            .and_then(|key| {
                self.rows
                    .iter()
                    .position(|row| (row.kind, row.path.clone()) == key)
            })
            .unwrap_or(scroll_top.item_ix.min(self.rows.len().saturating_sub(1)));
        self.scroll.scroll_to(gpui::ListOffset {
            item_ix: top,
            offset_in_item: scroll_top.offset_in_item,
        });
        self.selected = selected
            .and_then(|(kind, mut path)| {
                loop {
                    if let Some(index) = self
                        .rows
                        .iter()
                        .position(|row| row.kind == kind && row.path == path)
                    {
                        return Some(index);
                    }
                    if !path.pop() {
                        return self
                            .rows
                            .iter()
                            .position(|row| row.kind == kind && row.path.as_os_str().is_empty());
                    }
                }
            })
            .unwrap_or(self.selected.min(self.rows.len().saturating_sub(1)));
    }

    fn open_change(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.selected = index;
        if let Some(entry) = row
            .entry
            .and_then(|index| self.status.as_ref()?.entries.get(index))
            .cloned()
        {
            self.open_entry(entry, row.kind, true, cx);
        } else {
            let key = (row.kind, row.path);
            if !self.collapsed.remove(&key) {
                self.collapsed.insert(key);
            }
            self.rebuild_changes();
        }
        cx.notify();
    }

    fn choose_branch(&mut self, branch: String, cx: &mut Context<Self>) {
        if self.git_busy() || self.branch() == Some(branch.as_str()) {
            self.branch_picker = false;
            cx.notify();
            return;
        }
        let Some(terminal) = self.terminal.upgrade() else {
            return;
        };
        if !terminal.update(cx, |terminal, cx| terminal.begin_file_change(false, cx)) {
            self.operation_error =
                Some("Save or close changed editor files before switching branches.".into());
            cx.notify();
            return;
        }
        self.switching = true;
        self.operation_error = None;
        self.notice = None;
        self.branch_picker = false;
        self.diff_generation += 1;
        let root = self.root.clone();
        let task = cx
            .background_executor()
            .spawn(async move { project_git::switch_branch(&root, &branch) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = terminal.update(cx, |terminal, cx| terminal.end_file_change(cx));
            let _ = view.update(cx, |view, cx| {
                view.switching = false;
                match result {
                    Ok(()) => {
                        view.refresh(cx);
                        cx.emit(ProjectPanelEvent::BranchChanged);
                    }
                    Err(error) => {
                        view.operation_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens the branch select with the current branch highlighted, or closes it.
    fn toggle_branch_picker(&mut self) {
        if !self.branch_picker && self.not_repository {
            return;
        }
        self.branch_picker = !self.branch_picker;
        self.branch_creating = false;
        self.branch_error = None;
        if self.branch_picker {
            self.branch_selected = self
                .branch()
                .and_then(|branch| self.branches.iter().position(|name| name == branch))
                .unwrap_or(0);
            self.branch_scroll.scroll_to_item(self.branch_selected + 1);
        }
    }

    fn begin_create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy() || self.loading || self.not_repository {
            return;
        }
        self.branch_creating = true;
        self.branch_error = None;
        self.branch_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_creating = false;
        self.branch_error = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn submit_create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy() || self.loading || self.not_repository {
            return;
        }
        let name = self.branch_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.branch_error = Some("Write a branch name first.".into());
            cx.notify();
            return;
        }
        let Some(terminal) = self.terminal.upgrade() else {
            return;
        };
        if !terminal.update(cx, |terminal, cx| terminal.begin_file_change(true, cx)) {
            self.branch_error = Some("Wait for other file operations, then retry.".into());
            cx.notify();
            return;
        }
        self.switching = true;
        self.branch_error = None;
        self.operation_error = None;
        self.notice = None;
        let root = self.root.clone();
        let branch_name = name.clone();
        let task = cx
            .background_executor()
            .spawn(async move { project_git::create_branch(&root, &branch_name) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = terminal.update(cx, |terminal, cx| terminal.end_file_change(cx));
            let _ = view.update_in(cx, |view, window, cx| {
                view.switching = false;
                match result {
                    Ok(()) => {
                        view.branch_creating = false;
                        view.branch_picker = false;
                        view.branch_error = None;
                        view.branch_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        view.notice = Some(format!("Switched to new branch {name}."));
                        view.refresh(cx);
                        cx.emit(ProjectPanelEvent::BranchChanged);
                        window.focus(&view.focus);
                    }
                    Err(error) => {
                        view.branch_error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Keyboard handling while the branch select is open; returns whether the key was used.
    fn branch_picker_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let last = self.branches.len();
        match key {
            "up" => {
                self.branch_selected = self.branch_selected.saturating_sub(1);
                self.branch_scroll.scroll_to_item(self.branch_selected + 1);
            }
            "down" => {
                self.branch_selected = (self.branch_selected + 1).min(last);
                self.branch_scroll.scroll_to_item(self.branch_selected + 1);
            }
            "home" => {
                self.branch_selected = 0;
                self.branch_scroll.scroll_to_item(0);
            }
            "end" => {
                self.branch_selected = last;
                self.branch_scroll.scroll_to_item(last + 1);
            }
            "enter" | "space" => {
                if let Some(branch) = self.branches.get(self.branch_selected).cloned() {
                    self.choose_branch(branch, cx);
                } else {
                    self.begin_create_branch(window, cx);
                }
            }
            "escape" | "b" => {
                self.branch_picker = false;
                self.branch_creating = false;
                self.branch_error = None;
            }
            _ => return false,
        }
        true
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_discard.is_some() && event.keystroke.key == "escape" {
            self.pending_discard = None;
            window.focus(&self.focus);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.publish_picker && event.keystroke.key == "escape" {
            self.publish_picker = false;
            window.focus(&self.focus);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.branch_picker && self.branch_creating && event.keystroke.key == "escape" {
            self.cancel_create_branch(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.branch_picker
            && !self.branch_creating
            && self.focus.is_focused(window)
            && self.branch_picker_key(&event.keystroke.key, window, cx)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.history.visible && self.focus.is_focused(window) {
            self.history_key(event, window, cx);
            return;
        }
        if !self.focus.is_focused(window) {
            return;
        }
        match event.keystroke.key.as_str() {
            "f5" => self.refresh(cx),
            "b" if !self.git_busy() && !self.not_repository => self.toggle_branch_picker(),
            "up" => self.selected = self.selected.saturating_sub(1),
            "down" => self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1)),
            "home" => self.selected = 0,
            "end" => self.selected = self.rows.len().saturating_sub(1),
            "enter" | "space" => self.open_change(self.selected, cx),
            "left" | "right" => {
                if let Some(row) = self.rows.get(self.selected) {
                    let key = (row.kind, row.path.clone());
                    if row.entry.is_none()
                        && (self.collapsed.contains(&key) == (event.keystroke.key == "right"))
                    {
                        self.open_change(self.selected, cx);
                    } else if event.keystroke.key == "left" {
                        let depth = row.depth;
                        if let Some(index) = (0..self.selected)
                            .rev()
                            .find(|index| self.rows[*index].depth < depth)
                        {
                            self.selected = index;
                        }
                    } else {
                        self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1));
                    }
                }
            }
            _ => return,
        }
        self.selection_visible = true;
        self.scroll.scroll_to_reveal_item(self.selected);
        cx.stop_propagation();
        cx.notify();
    }

    fn row(&self, index: usize, focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_change_row(index, focused, cx)
    }
}

impl EventEmitter<ProjectPanelEvent> for GitPanel {}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_git_panel(window, cx)
    }
}

fn message(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .p(px(chrome::SIDEBAR_INSET))
        .text_color(theme::ash())
        .font_weight(FontWeight::NORMAL)
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .whitespace_normal()
        .child(text.into())
}

/// Inline failure notice with a single recovery action; it stays until acted on.
fn error_banner(message: String, action: impl IntoElement) -> impl IntoElement {
    div()
        .mx(px(8.0))
        .my(px(6.0))
        .p(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_start()
        .gap(px(8.0))
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(theme::error())
        .bg(theme::chrome())
        .child(
            svg()
                .path("icons/circle-x.svg")
                .mt(px(2.0))
                .size(px(PANEL_ICON_SIZE))
                .flex_shrink_0()
                .text_color(theme::error()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                .text_color(theme::bone())
                .child(message),
        )
        .child(div().flex_shrink_0().child(action))
}

fn panel_icon(path: &'static str) -> impl IntoElement {
    svg()
        .path(path)
        .size(px(PANEL_ICON_SIZE))
        .flex_shrink_0()
        .text_color(theme::ash())
}

fn row_metadata(text: &'static str, selected: bool) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .font_family(theme::mono())
        .font_weight(FontWeight::NORMAL)
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .text_color(if selected {
            theme::bone()
        } else {
            theme::ash()
        })
        .child(text)
}

fn project_icon(path: &std::path::Path, directory: bool, expanded: bool) -> impl IntoElement {
    // Catppuccin glyphs are multi-color; GPUI `svg()` tints an alpha mask.
    img(crate::assets::project_icon(path, directory, expanded))
        .size(px(16.0))
        .flex_shrink_0()
}

fn marker_color(marker: &str) -> gpui::Rgba {
    match marker {
        "!" | "D" => theme::error(),
        "A" | "U" => theme::git_added(),
        _ => theme::git_modified(),
    }
}

fn git_status_label(marker: &str) -> &'static str {
    match marker {
        "!" => "conflicted",
        "U" => "untracked",
        "A" => "added",
        "D" => "deleted",
        "R" => "renamed",
        "M" => "modified",
        _ => "changed",
    }
}

fn marker_priority(marker: &str) -> u8 {
    match marker {
        "!" => 4,
        "D" => 3,
        "M" | "R" => 2,
        "A" | "U" => 1,
        _ => 0,
    }
}

fn git_marker(entry: &GitEntry) -> &'static str {
    if entry.conflicted {
        "!"
    } else if entry.untracked {
        "U"
    } else if entry.index_status == 'A' {
        "A"
    } else if entry.index_status == 'D' || entry.worktree_status == 'D' {
        "D"
    } else if entry.index_status == 'R' || entry.worktree_status == 'R' {
        "R"
    } else {
        "M"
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
                .prefix(
                    svg()
                        .path("icons/search.svg")
                        .size(px(14.0))
                        .text_color(theme::ash()),
                ),
        )
}

fn filename(path: &std::path::Path) -> impl IntoElement {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let (stem, extension) = name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or((name.as_ref(), String::new()), |(stem, ext)| {
            (stem, format!(".{ext}"))
        });
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .child(div().min_w_0().truncate().child(stem.to_owned()))
        .when(!extension.is_empty(), |label| {
            label.child(div().flex_shrink_0().child(extension))
        })
}

pub(super) fn icon_control(
    id: &'static str,
    label: &'static str,
    icon: &'static str,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group(id)
        .size(px(28.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(rgba(0))
        .tab_index(0)
        .cursor_pointer()
        .hover(|style| style.bg(theme::panel_hover()))
        .focus_visible(|style| style.border_color(theme::focus()))
        .tooltip(text_tooltip(label))
        .child(
            svg()
                .path(icon)
                .size(px(PANEL_ICON_SIZE))
                .flex_shrink_0()
                .text_color(theme::ash())
                .group_hover(id, |style| style.text_color(theme::bone())),
        )
}
