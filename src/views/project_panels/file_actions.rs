use std::time::Duration;

use notify::Watcher;

use super::*;
use crate::views::controls::{deferred_menu_item, menu_item};

#[derive(Clone)]
pub(super) struct FileDrag {
    pub(super) paths: Arc<Vec<PathBuf>>,
}

impl Render for FileDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let n = self.paths.len();
        div()
            .px(px(10.0))
            .py(px(4.0))
            .box_border(
                chrome::CONTROL_RADIUS,
                theme::edge_hard(),
                theme::panel_lift(),
            )
            .font_family(chrome::CHROME_FONT)
            .text_size(px(12.0))
            .text_color(theme::bone())
            .child(format!("{n} item{}", plural(n)))
    }
}

#[derive(Clone, Copy)]
enum FileAction {
    Open,
    New { dir: bool },
    Rename,
    Clip { cut: bool },
    Paste,
    Duplicate,
    Trash,
    CopyPath { relative: bool },
    Reveal { root: bool },
    CopyProjectPath,
    Collapse,
    Hidden,
    Refresh,
    HideSidebar,
}

pub(super) struct NameEdit {
    input: Entity<InputState>,
    parent: PathBuf,
    source: Option<PathBuf>,
    directory: bool,
    _subscription: Subscription,
}

impl NameEdit {
    pub(super) fn render(
        &self,
        root: &Path,
        pending: bool,
        error: Option<&str>,
        cx: &mut Context<FilesPanel>,
    ) -> impl IntoElement {
        let heading = if self.source.is_some() {
            "Rename".to_owned()
        } else {
            let kind = if self.directory {
                "New folder"
            } else {
                "New file"
            };
            match self
                .parent
                .strip_prefix(root)
                .ok()
                .filter(|r| !r.as_os_str().is_empty())
            {
                Some(rel) => format!("{kind} in {}", rel.to_string_lossy()),
                None => kind.to_owned(),
            }
        };
        div()
            .id("name-edit-form")
            .col(6.0)
            .mx(px(12.0))
            .mb(px(8.0))
            .p(px(8.0))
            .box_border(chrome::CONTROL_RADIUS, theme::edge(), theme::chrome())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                if v.s.operation.is_none() && v.s.edit.take().is_some() {
                    v.s.operation_error = None;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &gpui_component::input::Escape, w, cx| {
                if v.s.operation.is_none() {
                    v.cancel_edit(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                detail_text(heading)
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::bone_dim()),
            )
            .child(
                Input::new(&self.input)
                    .h(px(32.0))
                    .disabled(pending)
                    .when(error.is_some(), |i| i.border_color(theme::error())),
            )
            .children(error.map(|e| detail_text(e.to_owned()).text_color(theme::error())))
            .child(detail_text("Enter to save · Esc to cancel"))
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" && v.s.operation.is_none() {
                    v.cancel_edit(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .row(6.0)
                    .child(quiet_btn("name-apply", "Apply", !pending).on_act(
                        !pending,
                        cx,
                        FilesPanel::finish_name,
                    ))
                    .child(quiet_btn("name-cancel", "Cancel", !pending).on_act(
                        !pending,
                        cx,
                        FilesPanel::cancel_edit,
                    )),
            )
    }
}

#[derive(Clone, Copy, PartialEq)]
enum MenuTarget {
    Panel,
    Root,
    File,
    Folder,
    Many(usize),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileClipboard {
    paths: Vec<PathBuf>,
    cut: bool,
}

fn read_file_clipboard(cx: &gpui::App) -> Option<FileClipboard> {
    cx.read_from_clipboard()
        .and_then(|item| item.metadata().and_then(|m| serde_json::from_str(m).ok()))
}

fn clipboard_transfer(cx: &gpui::App) -> Result<(Vec<PathBuf>, bool), String> {
    if let Some(clip) = read_file_clipboard(cx) {
        return Ok((clip.paths, clip.cut));
    }
    #[cfg(windows)]
    {
        file_operations::system_clipboard_files().map(|p| (p, false))
    }
    #[cfg(not(windows))]
    {
        Err("Copy files in the explorer first, or drag files here.".into())
    }
}

fn join_paths(paths: &[PathBuf], strip_root: Option<&Path>) -> String {
    paths
        .iter()
        .map(|p| {
            strip_root
                .and_then(|r| p.strip_prefix(r).ok())
                .unwrap_or(p)
                .to_string_lossy()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl FilesPanel {
    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.s.edit = None;
        self.s.operation_error = None;
        window.focus(&self.focus);
        cx.notify();
    }

    pub(super) fn select(&mut self, index: usize, toggle: bool, range: bool, previous: usize) {
        if index >= self.s.rows.len() {
            return;
        }
        if range {
            if self.s.marked.is_empty() {
                self.s.anchor = previous;
            }
            self.s.anchor = self.s.anchor.min(self.s.rows.len() - 1);
            let (lo, hi) = (self.s.anchor.min(index), self.s.anchor.max(index));
            self.s.marked = self.s.rows[lo..=hi]
                .iter()
                .map(|r| r.entry.path.clone())
                .collect();
        } else {
            let path = self.s.rows[index].entry.path.clone();
            if !toggle {
                self.s.marked.clear();
                self.s.marked.insert(path);
            } else if !self.s.marked.remove(&path) {
                self.s.marked.insert(path);
            }
            self.s.anchor = index;
        }
        self.s.selected = index;
        self.sync_marked_drag();
    }

    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
        let marked = self
            .s
            .rows
            .iter()
            .filter(|r| self.s.marked.contains(&r.entry.path))
            .map(|r| r.entry.path.clone())
            .collect();
        file_operations::unique_roots(marked)
    }

    pub(super) fn destination(&self) -> PathBuf {
        self.s
            .rows
            .get(self.s.selected)
            .filter(|r| self.s.marked.contains(&r.entry.path))
            .map(|r| entry_dir(&r.entry, &self.root))
            .unwrap_or_else(|| self.root.clone())
    }

    pub(super) fn perform(
        &mut self,
        operation: Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.s.operation.is_some() {
            return;
        }
        let affected = match &operation {
            Operation::Rename { from, .. } => vec![from.clone()],
            Operation::Transfer {
                paths, cut: true, ..
            }
            | Operation::Trash(paths) => paths.clone(),
            _ => Vec::new(),
        };
        let Some(terminal) = self.terminal.upgrade() else {
            return;
        };
        if terminal
            .read(cx)
            .paths_busy(&affected, matches!(operation, Operation::Trash(_)), cx)
        {
            self.s.operation_error = Some(
                "Save changed files and wait for open files to finish loading or saving, then retry."
                    .into(),
            );
            return cx.notify();
        }
        self.s.operation_error = None;
        if !terminal.update(cx, |t, cx| t.begin_file_change(true, cx)) {
            self.s.operation_error =
                Some("Wait for the current file operation to finish, then retry.".into());
            return cx.notify();
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.s.operation = Some(cancel.clone());
        let root = self.root.clone();
        let work = cx
            .background_executor()
            .spawn(async move { file_operations::run(&root, operation, &cancel) });
        cx.spawn_in(window, async move |view, cx| {
            let outcome = work.await;
            let _ = terminal.update(cx, |t, cx| {
                t.files_moved(&outcome.moved, cx);
                t.end_file_change(cx);
            });
            let _ = view.update_in(cx, |v, w, cx| v.apply_op_outcome(outcome, w, cx));
        })
        .detach();
        cx.notify();
    }

    fn apply_op_outcome(
        &mut self,
        outcome: file_operations::Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_edit = self.s.edit.is_some();
        let restore_focus =
            had_edit && (self.focus.contains_focused(window, cx) || window.focused(cx).is_none());
        self.s.operation = None;
        self.s.operation_error = outcome.error;
        if self.s.operation_error.is_none() {
            self.s.edit = None;
            if let Some(created) = outcome.created.first() {
                let anc = created
                    .ancestors()
                    .skip(1)
                    .take_while(|d| *d != self.root && d.starts_with(&self.root));
                self.s.expanded.extend(anc.map(Path::to_path_buf));
                self.s.pending_select = Some(created.clone());
            }
            if restore_focus {
                window.focus(&self.focus);
            }
        } else if restore_focus && let Some(edit) = &self.s.edit {
            edit.input.update(cx, |i, cx| i.focus(window, cx));
        }
        self.s.expanded = self
            .s
            .expanded
            .drain()
            .filter(|p| !outcome.removed.iter().any(|r| p.starts_with(r)))
            .map(|p| {
                outcome
                    .moved
                    .iter()
                    .find_map(|(from, to)| p.strip_prefix(from).ok().map(|rel| to.join(rel)))
                    .unwrap_or(p)
            })
            .collect();
        self.s.directories.retain(|p, _| {
            !outcome
                .removed
                .iter()
                .chain(outcome.moved.iter().map(|(f, _)| f))
                .any(|r| p.starts_with(r))
        });
        if !outcome.moved.is_empty()
            && let Some(clip) = read_file_clipboard(cx)
            && clip.cut
            && clip
                .paths
                .iter()
                .all(|p| outcome.moved.iter().any(|(f, _)| f == p))
        {
            cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        }
        self.refresh(cx);
        cx.emit(ProjectPanelEvent::FilesChanged);
    }

    fn begin_name(
        &mut self,
        directory: bool,
        rename: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.s.operation.is_some() {
            return;
        }
        let source = rename
            .then(|| self.selected_paths().into_iter().next())
            .flatten();
        if rename && source.is_none() {
            return;
        }
        let parent = source
            .as_ref()
            .and_then(|p| p.parent())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.destination());
        let name = source
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let _subscription = cx.subscribe_in(&input, window, |v, _, e, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                v.finish_name(w, cx);
            }
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.s.edit = Some(NameEdit {
            input,
            parent,
            source,
            directory,
            _subscription,
        });
        self.s.operation_error = None;
        cx.notify();
    }

    fn finish_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.s.operation.is_some() {
            return;
        }
        let Some(edit) = &self.s.edit else { return };
        let name = edit.input.read(cx).value().to_string();
        match file_operations::named_path(&edit.parent, &name) {
            Ok(path) => {
                let op = match &edit.source {
                    Some(from) => Operation::Rename {
                        from: from.clone(),
                        to: path,
                    },
                    None => Operation::Create {
                        path,
                        directory: edit.directory,
                    },
                };
                self.perform(op, window, cx);
            }
            Err(err) => {
                self.s.operation_error = Some(err);
                edit.input.update(cx, |i, cx| i.focus(window, cx));
                cx.notify();
            }
        }
    }

    fn action(&mut self, action: FileAction, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        match action {
            FileAction::Open => self.open_row(self.s.selected, cx),
            FileAction::New { dir } => return self.begin_name(dir, false, window, cx),
            FileAction::Rename => return self.begin_name(false, true, window, cx),
            FileAction::Clip { cut } if !paths.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(
                    join_paths(&paths, None),
                    FileClipboard {
                        paths: paths.clone(),
                        cut,
                    },
                ));
                #[cfg(windows)]
                if !cut {
                    self.s.operation_error =
                        file_operations::copy_to_system_clipboard(&paths).err();
                }
            }
            FileAction::Paste => match clipboard_transfer(cx) {
                Ok((paths, cut)) => {
                    let destination = self.destination();
                    return self.perform(
                        Operation::Transfer {
                            paths,
                            destination,
                            cut,
                        },
                        window,
                        cx,
                    );
                }
                Err(err) => self.s.operation_error = Some(err),
            },
            FileAction::Duplicate if !paths.is_empty() => {
                let destination = paths[0].parent().unwrap_or(&self.root).to_path_buf();
                return self.perform(
                    Operation::Transfer {
                        paths,
                        destination,
                        cut: false,
                    },
                    window,
                    cx,
                );
            }
            FileAction::Trash if !paths.is_empty() && self.s.operation.is_none() => {
                let prompt = window.prompt(
                    gpui::PromptLevel::Warning,
                    &format!("Move {} item(s) to the Recycle Bin?", paths.len()),
                    Some("You can restore them from the Recycle Bin."),
                    &["Cancel", "Move to Recycle Bin"],
                    cx,
                );
                cx.spawn_in(window, async move |view, cx| {
                    if prompt.await == Ok(1) {
                        let _ = view
                            .update_in(cx, |v, w, cx| v.perform(Operation::Trash(paths), w, cx));
                    }
                })
                .detach();
            }
            FileAction::CopyPath { relative } => {
                let root = relative.then_some(self.root.as_path());
                cx.write_to_clipboard(ClipboardItem::new_string(join_paths(&paths, root)));
            }
            FileAction::Reveal { root } => cx.reveal_path(if root {
                &self.root
            } else {
                paths.first().unwrap_or(&self.root)
            }),
            FileAction::CopyProjectPath => cx.write_to_clipboard(ClipboardItem::new_string(
                self.root.to_string_lossy().into_owned(),
            )),
            FileAction::Collapse => {
                self.s.expanded.clear();
                self.rebuild_rows();
            }
            FileAction::Hidden => {
                self.s.hide_hidden = !self.s.hide_hidden;
                self.rebuild_rows();
            }
            FileAction::HideSidebar => cx.emit(ProjectPanelEvent::ToggleSidebar),
            FileAction::Refresh => {
                self.refresh(cx);
                return cx.emit(ProjectPanelEvent::FilesChanged);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn file_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if self.s.operation.is_some() && key != "escape" {
            cx.stop_propagation();
            return true;
        }
        let action = match (m.control, m.shift, key) {
            (true, false, "c") => Some(FileAction::Clip { cut: false }),
            (true, false, "x") => Some(FileAction::Clip { cut: true }),
            (true, false, "v") => Some(FileAction::Paste),
            (true, false, "d") => Some(FileAction::Duplicate),
            (true, false, "n") => Some(FileAction::New { dir: false }),
            (true, true, "n") => Some(FileAction::New { dir: true }),
            (true, true, "c") => Some(FileAction::CopyPath { relative: true }),
            (false, false, "f2") => Some(FileAction::Rename),
            (false, false, "delete") => Some(FileAction::Trash),
            (false, false, "f5") => Some(FileAction::Refresh),
            _ => None,
        };
        if let Some(action) = action {
            self.action(action, window, cx);
            cx.stop_propagation();
            return true;
        }
        if m.control && key == "a" {
            self.s.marked = self.s.rows.iter().map(|r| r.entry.path.clone()).collect();
            self.s.selection_visible = !self.s.marked.is_empty();
            self.sync_marked_drag();
        } else if key == "escape" {
            if let Some(cancel) = &self.s.operation {
                cancel.store(true, Ordering::Release);
            } else if self.s.edit.is_some() {
                self.cancel_edit(window, cx);
                cx.stop_propagation();
                return true;
            } else {
                self.s.operation_error = None;
                self.clear_selection();
            }
        } else {
            return false;
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn mount_context_menu(
        &mut self,
        target: MenuTarget,
        position: Point<Pixels>,
        show_hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_paste = clipboard_transfer(cx).is_ok_and(|(p, _)| !p.is_empty());
        let (owner, focus) = (cx.entity(), self.focus.clone());
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            Self::menu(
                menu.action_context(focus),
                &owner,
                target,
                can_paste,
                show_hidden,
            )
        });
        let sub = cx.subscribe(&menu, |v, _, _: &gpui::DismissEvent, cx| {
            v.s.context_menu = None;
            cx.notify();
        });
        window.focus(&menu.read(cx).focus_handle(cx));
        self.s.context_menu = Some((menu, position, sub));
        cx.notify();
    }

    pub(super) fn open_root_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.s.operation.is_none() && self.s.edit.take().is_some() {
            self.s.operation_error = None;
        }
        self.clear_selection();
        self.mount_context_menu(MenuTarget::Root, position, !self.s.hide_hidden, window, cx);
    }

    pub(super) fn open_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.s.operation.is_none() && self.s.edit.take().is_some() {
            self.s.operation_error = None;
        }
        let Some(row) = self.s.rows.get(index) else {
            return;
        };
        let is_dir = row.entry.is_dir;
        if !self.s.marked.contains(&row.entry.path) {
            self.select(index, false, false, index);
        }
        self.s.selection_visible = !self.s.marked.is_empty();
        let visible_marked = self
            .s
            .rows
            .iter()
            .filter(|r| self.s.marked.contains(&r.entry.path))
            .count();
        let target = match visible_marked {
            0 | 1 if is_dir => MenuTarget::Folder,
            0 | 1 => MenuTarget::File,
            count => MenuTarget::Many(count),
        };
        self.mount_context_menu(target, position, false, window, cx);
    }

    fn menu(
        menu: PopupMenu,
        owner: &Entity<Self>,
        target: MenuTarget,
        can_paste: bool,
        show_hidden: bool,
    ) -> PopupMenu {
        let act = |label: &str, key: Option<&'static str>, action: FileAction| {
            deferred_menu_item(label.to_owned(), key, owner, move |v, w, cx| {
                v.action(action, w, cx)
            })
        };
        if matches!(target, MenuTarget::Panel | MenuTarget::Root) {
            return menu
                .when(target == MenuTarget::Root, |m| {
                    m.item(act(
                        "New file",
                        Some("Ctrl+N"),
                        FileAction::New { dir: false },
                    ))
                    .item(act(
                        "New folder",
                        Some("Ctrl+Shift+N"),
                        FileAction::New { dir: true },
                    ))
                    .item(act("Paste", Some("Ctrl+V"), FileAction::Paste).disabled(!can_paste))
                    .separator()
                })
                .item(act("Show hidden files", None, FileAction::Hidden).checked(show_hidden))
                .item(act("Refresh", Some("F5"), FileAction::Refresh))
                .separator()
                .item(act(
                    "Reveal project in File Explorer",
                    None,
                    FileAction::Reveal { root: true },
                ))
                .item(act("Copy project path", None, FileAction::CopyProjectPath))
                .separator()
                .item(act(
                    "Hide sidebar",
                    Some("Ctrl+Shift+B"),
                    FileAction::HideSidebar,
                ));
        }
        let many = match target {
            MenuTarget::Many(n) => Some(n),
            _ => None,
        };
        let trash = match many {
            Some(n) => format!("Move {n} items to Recycle Bin"),
            None => "Move to Recycle Bin".to_owned(),
        };
        let copy_path = if many.is_some() {
            "Copy paths"
        } else {
            "Copy path"
        };
        let copy_rel = if many.is_some() {
            "Copy relative paths"
        } else {
            "Copy relative path"
        };
        menu.when_some(many, |m, n| {
            m.item(menu_item(format!("{n} items selected"), None).disabled(true))
                .separator()
        })
        .when(target == MenuTarget::File, |m| {
            m.item(act("Open", Some("Enter"), FileAction::Open))
                .separator()
        })
        .when(target == MenuTarget::Folder, |m| {
            m.item(act(
                "New file",
                Some("Ctrl+N"),
                FileAction::New { dir: false },
            ))
            .item(act(
                "New folder",
                Some("Ctrl+Shift+N"),
                FileAction::New { dir: true },
            ))
            .separator()
        })
        .item(act("Cut", Some("Ctrl+X"), FileAction::Clip { cut: true }))
        .item(act("Copy", Some("Ctrl+C"), FileAction::Clip { cut: false }))
        .when(many.is_none(), |m| {
            m.item(act("Paste", Some("Ctrl+V"), FileAction::Paste).disabled(!can_paste))
        })
        .item(act("Duplicate", Some("Ctrl+D"), FileAction::Duplicate))
        .separator()
        .item(act(
            copy_path,
            None,
            FileAction::CopyPath { relative: false },
        ))
        .item(act(
            copy_rel,
            Some("Ctrl+Shift+C"),
            FileAction::CopyPath { relative: true },
        ))
        .when(many.is_none(), |m| {
            m.item(act(
                "Reveal in File Explorer",
                None,
                FileAction::Reveal { root: false },
            ))
        })
        .separator()
        .when(many.is_none(), |m| {
            m.item(act("Rename", Some("F2"), FileAction::Rename))
        })
        .item(act(&trash, Some("Delete"), FileAction::Trash))
    }

    pub(super) fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_component::{
            button::{Button, ButtonVariants},
            menu::DropdownMenu,
        };
        let (owner, more_owner) = (cx.entity(), cx.entity());
        let (focus, more_focus) = (self.focus.clone(), self.focus.clone());
        let (pending, show_hidden) = (self.s.operation.is_some(), !self.s.hide_hidden);
        div()
            .row(2.0)
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("new-file-menu")
                    .child(
                        div()
                            .row(4.0)
                            .font_family(chrome::CHROME_FONT)
                            .font_weight(FontWeight::NORMAL)
                            .text_size(px(12.0))
                            .text_color(theme::ash())
                            .child(icon_svg("icons/plus.svg", 12.0, theme::ash()))
                            .child("New"),
                    )
                    .px(px(4.0))
                    .ghost()
                    .h(px(28.0))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .dropdown_menu(move |menu, _, _| {
                        let new_item = |label, dir| {
                            deferred_menu_item(label, None, &owner, move |v, w, cx| {
                                v.action(FileAction::New { dir }, w, cx)
                            })
                            .disabled(pending)
                        };
                        menu.action_context(focus.clone())
                            .item(new_item("New file", false))
                            .item(new_item("New folder", true))
                    }),
            )
            .children((!self.s.expanded.is_empty()).then(|| {
                hdr_btn(
                    "collapse-files",
                    "icons/collapse-all.svg",
                    PANEL_ICON_SIZE,
                    "Collapse all folders",
                    true,
                )
                .debug_selector(|| "collapse-files".into())
                .on_row_act(true, cx, |v, w, cx| v.action(FileAction::Collapse, w, cx))
            }))
            .child(
                div()
                    .id("file-tree-actions-tip")
                    .tooltip(text_tooltip("More actions"))
                    .child(
                        Button::new("file-tree-actions")
                            .ghost()
                            .size(px(28.0))
                            .p_0()
                            .child(panel_icon("icons/overflow.svg"))
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .dropdown_menu(move |m, _, _| {
                                Self::menu(
                                    m.action_context(more_focus.clone()),
                                    &more_owner,
                                    MenuTarget::Panel,
                                    false,
                                    show_hidden,
                                )
                            }),
                    ),
            )
            .children(pending.then(|| {
                quiet_btn("cancel-file-op", "Cancel", true).on_row_act(true, cx, |v, _, cx| {
                    if let Some(cancel) = &v.s.operation {
                        cancel.store(true, Ordering::Release);
                    }
                    cx.notify();
                })
            }))
    }

    pub(super) fn start_watching(&mut self, cx: &mut Context<Self>) {
        if self.s.watching {
            return;
        }
        self.s.watching = true;
        let (root, root_filter) = (self.root.clone(), self.root.clone());
        let fs_dirty = Arc::new(AtomicBool::new(false));
        let watch_failed = Arc::new(AtomicBool::new(false));
        let (fs_cb, fail_cb) = (Arc::clone(&fs_dirty), Arc::clone(&watch_failed));
        let (tx, rx) = async_channel::bounded::<()>(1);
        let work = cx.background_executor().spawn(async move {
            let mut watcher =
                notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
                    if handle_watch_event(&root_filter, ev, &fs_cb, &fail_cb) {
                        let _ = tx.try_send(());
                    }
                })?;
            watcher.watch(&root, notify::RecursiveMode::Recursive)?;
            Ok::<_, notify::Error>(watcher)
        });
        self.s.watch_task = Some(cx.spawn(async move |view, cx| {
            let watcher = work.await;
            let attached = view.update(cx, |v, cx| match watcher {
                Ok(w) => v.s.watcher = Some(w),
                Err(_) => {
                    v.s.operation_error =
                        Some("Automatic refresh is unavailable. Press F5 to refresh.".into());
                    cx.notify();
                }
            });
            if attached.is_err() {
                return;
            }
            while rx.recv().await.is_ok() {
                // Trailing-edge debounce bounded to ~1s so build storms coalesce into one refresh.
                let mut waited = 0u32;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    waited += 250;
                    if std::iter::from_fn(|| rx.try_recv().ok()).count() == 0 || waited >= 1_000 {
                        break;
                    }
                }
                let fs_changed = fs_dirty.swap(false, Ordering::AcqRel);
                let failed = watch_failed.swap(false, Ordering::AcqRel);
                let ok = view.update(cx, |v, cx| {
                    if failed {
                        v.s.operation_error =
                            Some("File watching missed a change. Press F5 to refresh.".into());
                    }
                    if fs_changed || failed {
                        v.refresh(cx);
                    }
                    cx.emit(ProjectPanelEvent::FilesChanged);
                });
                if ok.is_err() {
                    break;
                }
            }
        }));
    }
}

impl Drop for FilesPanel {
    fn drop(&mut self) {
        cancel_flag(&mut self.s.filter.cancel);
        cancel_flag(&mut self.s.operation);
    }
}

fn handle_watch_event(
    root: &Path,
    event: notify::Result<notify::Event>,
    fs_dirty: &AtomicBool,
    watch_failed: &AtomicBool,
) -> bool {
    let Ok(event) = event else {
        fs_dirty.store(true, Ordering::Release);
        watch_failed.store(true, Ordering::Release);
        return true;
    };
    if matches!(event.kind, notify::EventKind::Access(_)) {
        return false;
    }
    if event.paths.is_empty() {
        fs_dirty.store(true, Ordering::Release);
        return true;
    }
    let mut relevant = false;
    for path in &event.paths {
        match classify_watch_path(root, path) {
            WatchKind::Ignore => {}
            WatchKind::GitOnly => relevant = true,
            WatchKind::Worktree => {
                relevant = true;
                fs_dirty.store(true, Ordering::Release);
            }
        }
    }
    relevant
}

enum WatchKind {
    Ignore,
    GitOnly,
    Worktree,
}

const IGNORED_WATCH_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".parcel-cache",
    "__pycache__",
    ".venv",
    "venv",
];

/// Ignores noisy build/dependency trees and internal `.git` churn while classifying
/// `.git/HEAD`, `.git/index`, and local branch refs as `GitOnly` so terminal Git
/// commands wake the Git panel without triggering a file-tree reload.
fn classify_watch_path(root: &Path, path: &Path) -> WatchKind {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut parts = rel.components().filter_map(|c| c.as_os_str().to_str());
    let Some(first) = parts.next() else {
        return WatchKind::Worktree;
    };
    if first.eq_ignore_ascii_case(".git") {
        let Some(second) = parts.next() else {
            return WatchKind::Ignore;
        };
        let relevant = ["index", "head", "merge_head", "rebase_head"]
            .iter()
            .any(|k| second.eq_ignore_ascii_case(k))
            || (second.eq_ignore_ascii_case("refs")
                && parts
                    .next()
                    .is_some_and(|c| c.eq_ignore_ascii_case("heads")));
        return if relevant {
            WatchKind::GitOnly
        } else {
            WatchKind::Ignore
        };
    }
    if std::iter::once(first)
        .chain(parts)
        .any(|p| IGNORED_WATCH_DIRS.contains(&p))
    {
        WatchKind::Ignore
    } else {
        WatchKind::Worktree
    }
}

/// Rejects drops that would nest a folder in itself or move items where they
/// already are, so the tree never highlights a target that would only fail.
pub(super) fn accepts_drop(paths: &[PathBuf], destination: &Path, cut: bool) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .all(|p| !destination.starts_with(p) && !(cut && p.parent() == Some(destination)))
}
