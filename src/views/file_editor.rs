//! Native GPUI code editor with virtualized line rendering, async tree-sitter
//! syntax highlighting, find & replace, go to line, soft wrap, and undo/redo.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, Bounds, ClickEvent, ClipboardItem, Context, CursorStyle, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, FontWeight, IntoElement, KeyBinding, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollWheelEvent,
    SharedString, Subscription, Task, UTF16Selection, Window, actions, div, img, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Theme, ThemeMode};

use super::controls::{
    ButtonVariant, OnClickIf, action_button, button, detail_text, hover_label, icon_button,
    lazy_tooltip, pane_placeholder, text_tooltip,
};
use crate::services::accessibility;
use crate::services::clipboard::{self, PasteContent};
use crate::services::keymap::ShortcutGroup;
use crate::services::project_files::{self, FileError, FileSnapshot, LineEnding};
use crate::services::terminal_font::TerminalFont;
use crate::syntax::{self, DocumentHighlights};
use crate::theme::{self, terminal_manager as chrome};

#[path = "file_editor/buffer.rs"]
mod buffer;
#[path = "file_editor/element.rs"]
mod element;
#[path = "file_editor/highlight.rs"]
mod highlight;

use buffer::{EditDelta, EditorDoc, IndentStyle, Position, Selection, find_matches};
use element::{
    EditorElement, EditorGeometry, EditorRenderCache, LayoutCache, ScrollbarMetrics, TOP_PAD,
};
use highlight::EditorSyntax;

actions!(file_editor, [SaveFile, Indent, Outdent]);

const SURFACE_CONTEXT: &str = "FileEditorSurface";
const SYNTAX_DEBOUNCE_EDIT: Duration = Duration::from_millis(60);
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(530);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileEditorEvent {
    Changed,
    Saved,
    CloseReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Char,
    Word {
        anchor_start: usize,
        anchor_end: usize,
    },
    Line {
        anchor_line: usize,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollbarDrag {
    pub(super) vertical: bool,
    pointer_offset: f32,
}

#[derive(Default)]
struct SearchState {
    open: bool,
    replace_open: bool,
    query: String,
    replace_text: String,
    case_sensitive: bool,
    whole_word: bool,
    matches: Vec<Range<usize>>,
    active_match: Option<usize>,
}

#[derive(Default)]
pub(super) struct EditorUiState {
    pub(super) soft_wrap: bool,
    pub(super) show_whitespace: bool,
    pub(super) scroll_x: f32,
    pub(super) scroll_y: f32,
    pub(super) cursor_visible: bool,
    pub(super) composition: String,
    selecting: Option<DragMode>,
    pub(super) scrollbar_drag: Option<ScrollbarDrag>,
    pub(super) hover_v_scrollbar: bool,
    pub(super) hover_h_scrollbar: bool,
    pub(super) hover_gutter: bool,
    goto_open: bool,
    goto_error: Option<&'static str>,
    loading: bool,
    saving: bool,
    saves_locked: bool,
    error: Option<FileError>,
    error_during_load: bool,
    prompt_pending: bool,
    close_after_save: bool,
    pending_position: Option<Position>,
    generation: u64,
    syntax_generation: u64,
    pub(super) syntax_installed_generation: u64,
    syntax_trailing_edits: Vec<(u64, EditDelta)>,
    selected_chars_cache: (u64, usize, usize, usize),
}

pub(crate) struct FileEditor {
    project: PathBuf,
    path: PathBuf,
    language: Option<&'static str>,
    focus_handle: FocusHandle,
    doc: EditorDoc,
    syntax: EditorSyntax,
    parked_syntax: Option<DocumentHighlights>,
    layout: LayoutCache,
    render_cache: EditorRenderCache,
    geometry: Option<EditorGeometry>,
    search: SearchState,
    find_input: Option<Entity<InputState>>,
    replace_input: Option<Entity<InputState>>,
    goto_input: Option<Entity<InputState>>,
    snapshot: Option<Arc<FileSnapshot>>,
    pub(super) ui: EditorUiState,
    _subscriptions: Vec<Subscription>,
    _load_task: Option<Task<()>>,
    _save_task: Option<Task<()>>,
    _syntax_task: Option<Task<()>>,
    _blink_task: Option<Task<()>>,
}

impl FileEditor {
    pub(crate) fn initialize(cx: &mut App) {
        gpui_component::init(cx);
        Self::apply_appearance(cx);
        super::shortcuts::bind_group(cx, ShortcutGroup::Editor);
        cx.bind_keys([
            KeyBinding::new("tab", Indent, Some(SURFACE_CONTEXT)),
            KeyBinding::new("shift-tab", Outdent, Some(SURFACE_CONTEXT)),
        ]);
    }

    pub(crate) fn apply_appearance(cx: &mut App) {
        Theme::change(
            if theme::appearance().is_dark() {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );
        let t = Theme::global_mut(cx);
        t.font_family = chrome::CHROME_FONT.into();
        t.font_size = px(16.0);
        t.mono_font_family = theme::mono();
        t.mono_font_size = px(theme::T_MONO);
        (t.background, t.foreground) = (theme::canvas().into(), theme::bone().into());
        (t.border, t.input) = (theme::edge().into(), theme::edge().into());
        (t.caret, t.ring, t.selection) = (
            theme::focus().into(),
            theme::focus().into(),
            theme::selection().into(),
        );
        (t.muted, t.muted_foreground) = (theme::panel().into(), theme::ash().into());
        (t.popover, t.popover_foreground) = (theme::panel_lift().into(), theme::bone().into());
        (t.accent, t.accent_foreground) = (theme::selection().into(), theme::bone().into());
        (t.scrollbar, t.scrollbar_thumb, t.scrollbar_thumb_hover) = (
            theme::canvas().into(),
            theme::edge().into(),
            theme::ash().into(),
        );
        (t.radius, t.shadow) = (px(chrome::CONTROL_RADIUS), false);
        Arc::make_mut(&mut t.highlight_theme).style.syntax = theme::syntax::colors();
    }

    pub(crate) fn open(
        project: PathBuf,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = syntax::language_for_path(&path);
        let focus_handle = cx.focus_handle().tab_stop(true);
        let subs = vec![
            cx.observe_global::<TerminalFont>(|_, cx| cx.notify()),
            cx.on_focus_in(&focus_handle, window, |e, w, cx| {
                e.reset_cursor_blink(w, cx);
                cx.notify();
            }),
            cx.on_focus_out(&focus_handle, window, |e, _, _, cx| {
                e._blink_task = None;
                e.ui.cursor_visible = true;
                e.ui.composition.clear();
                e.ui.selecting = None;
                e.ui.scrollbar_drag = None;
                cx.notify();
            }),
        ];
        let mut editor = Self {
            project,
            path,
            language,
            focus_handle,
            doc: EditorDoc::new("", language),
            syntax: EditorSyntax::new(),
            parked_syntax: None,
            layout: LayoutCache::default(),
            render_cache: EditorRenderCache::default(),
            geometry: None,
            search: SearchState::default(),
            find_input: None,
            replace_input: None,
            goto_input: None,
            snapshot: None,
            ui: EditorUiState {
                cursor_visible: true,
                selected_chars_cache: (u64::MAX, 0, 0, 0),
                ..Default::default()
            },
            _subscriptions: subs,
            _load_task: None,
            _save_task: None,
            _syntax_task: None,
            _blink_task: None,
        };
        editor.load(window, cx);
        editor
    }

    pub(crate) fn title(&self) -> String {
        self.path
            .file_name()
            .map_or_else(|| "File".into(), |n| n.to_string_lossy().into_owned())
    }
    pub(crate) fn focus(&self, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.focus_handle);
    }
    fn is_read_only(&self) -> bool {
        self.ui.loading || self.ui.saves_locked || self.snapshot.is_none()
    }
    pub(crate) fn is_dirty(&self) -> bool {
        self.snapshot.is_some() && self.doc.is_dirty()
    }
    pub(crate) fn is_saving(&self) -> bool {
        self.ui.saving
    }
    pub(crate) fn is_busy(&self) -> bool {
        self.ui.loading || self.ui.saving
    }
    pub(crate) fn lock_saves(&mut self, locked: bool, cx: &mut Context<Self>) {
        self.ui.saves_locked = locked;
        cx.notify();
    }

    pub(crate) fn reveal_position(
        &mut self,
        line: u32,
        column: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pos = Position {
            line: line.saturating_sub(1),
            character: column.unwrap_or(1).saturating_sub(1),
        };
        if self.snapshot.is_some() && !self.ui.loading {
            self.ui.pending_position = None;
            self.doc.set_cursor_position(pos);
            self.ensure_cursor_visible(true);
            self.reset_cursor_blink(window, cx);
            cx.notify();
        } else {
            self.ui.pending_position = Some(pos);
        }
    }

    pub(crate) fn retarget(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let language = syntax::language_for_path(&path);
        let changed = language != self.language;
        (self.language, self.path) = (language, path.clone());
        if let Some(snap) = &mut self.snapshot {
            Arc::make_mut(snap).path = path;
        }
        if changed {
            if self.doc.buffer.len_bytes() == 0 {
                self.doc.indent = IndentStyle::default_for_language(language);
            }
            self.parked_syntax = None;
            self.syntax.clear();
            self.ui.syntax_installed_generation =
                self.ui.syntax_installed_generation.wrapping_add(1);
            self.schedule_syntax_parse(false, cx);
        }
        cx.notify();
    }

    pub(crate) fn reload_clean(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty() {
            self.load(window, cx);
        }
    }

    fn spawn_io<T: Send + 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        generation: u64,
        work: impl FnOnce() -> T + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let task = cx.background_executor().spawn(async move { work() });
        let handle = window.window_handle();
        cx.spawn(async move |editor, cx| {
            let result = task.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = editor.update(cx, |e, cx| {
                    if e.ui.generation == generation {
                        apply(e, result, window, cx);
                    }
                });
            });
        })
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.loading || self.ui.saving {
            return;
        }
        let (project, path) = (self.project.clone(), self.path.clone());
        self.ui.generation = self.ui.generation.wrapping_add(1);
        (self.ui.loading, self.ui.error, self.ui.error_during_load) = (true, None, true);
        self._load_task = Some(self.spawn_io(
            window,
            cx,
            self.ui.generation,
            move || project_files::load_text_file(&project, &path),
            |e, result, window, cx| {
                e.ui.loading = false;
                match result {
                    Ok(snap) => {
                        if let Some(lang) = e.language
                            && e.parked_syntax.is_none()
                        {
                            e.parked_syntax = e.syntax.take_if_language(lang);
                        }
                        e.doc.reset(&snap.text, e.language);
                        e.syntax.clear();
                        e.layout.clear();
                        e.render_cache.clear_code();
                        e.ui.syntax_installed_generation =
                            e.ui.syntax_installed_generation.wrapping_add(1);
                        e.ui.syntax_trailing_edits.clear();
                        (e.ui.scroll_x, e.ui.scroll_y, e.snapshot, e.ui.error) =
                            (0.0, 0.0, Some(Arc::new(snap)), None);
                        if let Some(pos) = e.ui.pending_position.take() {
                            e.doc.set_cursor_position(pos);
                            e.ensure_cursor_visible(true);
                        }
                        e.recompute_search_matches();
                        e.schedule_syntax_parse(false, cx);
                        e.reset_cursor_blink(window, cx);
                    }
                    Err(err) => e.ui.error = Some(err),
                }
                cx.emit(FileEditorEvent::Changed);
                cx.notify();
            },
        ));
        cx.emit(FileEditorEvent::Changed);
        cx.notify();
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.saves_locked || self.ui.loading || self.ui.saving || !self.is_dirty() {
            return;
        }
        let Some(snap) = self.snapshot.clone() else {
            return;
        };
        let (project, rope, saved_rev) = (
            self.project.clone(),
            self.doc.buffer.rope().clone(),
            self.doc.revision(),
        );
        self.doc.begin_save(saved_rev);
        (self.ui.saving, self.ui.error, self.ui.error_during_load) = (true, None, false);
        self._save_task = Some(self.spawn_io(
            window,
            cx,
            self.ui.generation,
            move || project_files::save_text_file(&project, &snap, &rope.to_string()),
            move |e, result, window, cx| {
                e.ui.saving = false;
                match result {
                    Ok(snap) => {
                        e.snapshot = Some(Arc::new(snap));
                        e.doc.mark_saved(saved_rev);
                        e.ui.error = None;
                        cx.emit(FileEditorEvent::Saved);
                        if e.ui.close_after_save {
                            e.ui.close_after_save = false;
                            if e.is_dirty() {
                                e.request_close(window, cx);
                            } else {
                                cx.emit(FileEditorEvent::CloseReady);
                            }
                        } else if window.focused(cx).is_none() {
                            e.focus(window, cx);
                        }
                    }
                    Err(err) => {
                        e.doc.finish_save(None);
                        e.ui.error = Some(err);
                        e.ui.close_after_save = false;
                    }
                }
                cx.emit(FileEditorEvent::Changed);
                cx.notify();
            },
        ));
        cx.emit(FileEditorEvent::Changed);
        cx.notify();
    }

    fn confirm_prompt(
        &mut self,
        title: &str,
        detail: &str,
        buttons: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
        on_answer: impl FnOnce(&mut Self, Option<usize>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.ui.prompt_pending {
            return;
        }
        self.ui.prompt_pending = true;
        let answer = window.prompt(gpui::PromptLevel::Warning, title, Some(detail), buttons, cx);
        let handle = window.window_handle();
        cx.spawn(async move |editor, cx| {
            let choice = answer.await.ok();
            let _ = handle.update(cx, |_, window, cx| {
                let _ = editor.update(cx, |e, cx| {
                    e.ui.prompt_pending = false;
                    on_answer(e, choice, window, cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.prompt_pending {
            return;
        }
        if self.ui.saving {
            self.ui.close_after_save = true;
            return;
        }
        if !self.is_dirty() {
            cx.emit(FileEditorEvent::CloseReady);
            return;
        }
        let title = format!("Save changes to {}?", self.title());
        self.confirm_prompt(
            &title,
            "Your unsaved edits will be lost if you discard them.",
            &["Cancel", "Save", "Discard"],
            window,
            cx,
            |e, ans, w, cx| match ans {
                Some(1) if e.is_dirty() => {
                    e.ui.close_after_save = true;
                    e.save(w, cx);
                }
                Some(1 | 2) => cx.emit(FileEditorEvent::CloseReady),
                _ => e.focus(w, cx),
            },
        );
    }

    fn request_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.prompt_pending || self.ui.loading || self.ui.saving {
            return;
        }
        if !self.is_dirty() {
            self.load(window, cx);
            return;
        }
        self.confirm_prompt(
            "Reload this file from disk?",
            "Reloading discards your unsaved edits. Copy any changes you want to keep first.",
            &["Cancel", "Reload"],
            window,
            cx,
            |e, ans, w, cx| {
                if ans == Some(1) {
                    e.load(w, cx);
                }
                e.focus(w, cx);
            },
        );
    }

    fn schedule_syntax_parse(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let Some(language) = self.language else {
            self.parked_syntax = None;
            self.syntax.clear();
            self.ui.syntax_trailing_edits.clear();
            self._syntax_task = None;
            return;
        };
        self.ui.syntax_generation = self.ui.syntax_generation.wrapping_add(1);
        let sgen = self.ui.syntax_generation;
        let bg = cx.background_executor().clone();
        self._syntax_task = Some(cx.spawn(async move |editor, cx| {
            if debounce {
                bg.timer(SYNTAX_DEBOUNCE_EDIT).await;
            }
            let Ok(Some((ver, rope, existing))) = editor.update(cx, |e, _| {
                if e.ui.syntax_generation != sgen {
                    return None;
                }
                let existing = e
                    .parked_syntax
                    .take()
                    .filter(|d| d.language() == language)
                    .or_else(|| e.syntax.take_if_language(language));
                Some((
                    e.doc.buffer.version(),
                    e.doc.buffer.rope().clone(),
                    existing,
                ))
            }) else {
                return;
            };
            let parsed = bg
                .spawn(async move {
                    match existing {
                        Some(mut doc) => {
                            doc.reparse(&rope);
                            doc
                        }
                        None => DocumentHighlights::parse_rope(&rope, language),
                    }
                })
                .await;
            let _ = editor.update(cx, |e, cx| {
                if e.ui.syntax_generation != sgen {
                    if e.language == Some(parsed.language()) && e.parked_syntax.is_none() {
                        e.parked_syntax = Some(parsed);
                    }
                    return;
                }
                let trailing =
                    e.ui.syntax_trailing_edits
                        .iter()
                        .filter(|(v, _)| *v > ver)
                        .map(|(_, d)| *d)
                        .collect();
                e.ui.syntax_trailing_edits.clear();
                e.syntax.install(parsed, trailing);
                e.ui.syntax_installed_generation = e.ui.syntax_installed_generation.wrapping_add(1);
                cx.notify();
            });
        }));
    }

    fn after_edit(&mut self, deltas: &[EditDelta], window: &mut Window, cx: &mut Context<Self>) {
        let active: Vec<EditDelta> = deltas.iter().copied().filter(|d| !d.is_noop()).collect();
        if !active.is_empty() {
            let ver = self.doc.buffer.version();
            if active.len() == 1 {
                let shifted = self.layout.apply_edit(
                    &self.doc.buffer,
                    ver.wrapping_sub(1),
                    active[0],
                    self.doc.indent.width,
                );
                self.render_cache.invalidate_edit(ver, active[0], shifted);
            } else {
                self.layout.clear();
                self.render_cache.invalidate_from_line(
                    ver,
                    active.iter().map(|d| d.start_line).min().unwrap_or(0),
                );
            }
            if self.language.is_some() {
                for &d in &active {
                    self.syntax.record_delta(d);
                    if self.ui.syntax_trailing_edits.len() < 128 {
                        self.ui.syntax_trailing_edits.push((ver, d));
                    }
                }
            }
            self.recompute_search_matches();
            self.schedule_syntax_parse(true, cx);
            cx.emit(FileEditorEvent::Changed);
        }
        self.ensure_cursor_visible(false);
        self.reset_cursor_blink(window, cx);
        cx.notify();
    }

    fn reset_cursor_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ui.cursor_visible = true;
        if !accessibility::motion_enabled() || !self.focus_handle.is_focused(window) {
            self._blink_task = None;
            return;
        }
        let exec = cx.background_executor().clone();
        self._blink_task = Some(cx.spawn(async move |editor, cx| {
            loop {
                exec.timer(CURSOR_BLINK_INTERVAL).await;
                let Ok(keep) = editor.update(cx, |e, cx| {
                    let on = accessibility::motion_enabled();
                    e.ui.cursor_visible = if on { !e.ui.cursor_visible } else { true };
                    cx.notify();
                    on
                }) else {
                    break;
                };
                if !keep {
                    break;
                }
            }
        }));
    }

    fn ensure_cursor_visible(&mut self, center: bool) {
        let Some(g) = &self.geometry else {
            return;
        };
        let (li, col) = self.doc.buffer.byte_to_line_col(self.doc.selection.head);
        let (tw, lh, cw) = (
            self.doc.indent.width.max(1),
            g.line_height.max(1.0),
            g.char_width.max(1.0),
        );
        let (vw, vh) = (
            f32::from(g.text_bounds.size.width).max(1.0),
            (f32::from(g.text_bounds.size.height) - TOP_PAD).max(lh),
        );
        if self.ui.soft_wrap {
            self.layout
                .ensure_wrap(&self.doc.buffer, (vw / cw).floor().max(8.0) as usize, tw);
        }
        let total = self.layout.total_rows(&self.doc.buffer, self.ui.soft_wrap);
        let max_y =
            (total as f32 * lh + if total > 1 { (vh * 0.5).floor() } else { 0.0 } - vh).max(0.0);
        let top = self.layout.row_for_line_col(self.ui.soft_wrap, li, col) as f32 * lh;
        if center {
            self.ui.scroll_y = (top - vh * 0.4).clamp(0.0, max_y);
        } else {
            let m = lh.min(vh * 0.25);
            if top < self.ui.scroll_y + m {
                self.ui.scroll_y = (top - m).max(0.0);
            } else if top + lh > self.ui.scroll_y + vh - m {
                self.ui.scroll_y = (top + lh - vh + m).clamp(0.0, max_y);
            }
        }
        if self.ui.soft_wrap {
            self.ui.scroll_x = 0.0;
        } else {
            let x = buffer::visual_column(&self.doc.buffer.line(li), col, tw) as f32 * cw;
            let hm = (cw * 4.0).min(vw * 0.25);
            if x < self.ui.scroll_x + hm {
                self.ui.scroll_x = (x - hm).max(0.0);
            } else if x > self.ui.scroll_x + vw - hm {
                self.ui.scroll_x = (x - vw + hm).max(0.0);
            }
        }
    }

    fn toggle_soft_wrap(&mut self, cx: &mut Context<Self>) {
        self.ui.soft_wrap = !self.ui.soft_wrap;
        if self.ui.soft_wrap {
            self.ui.scroll_x = 0.0;
        }
        self.ensure_cursor_visible(false);
        cx.notify();
    }

    fn toggle_whitespace(&mut self, cx: &mut Context<Self>) {
        self.ui.show_whitespace = !self.ui.show_whitespace;
        cx.notify();
    }

    fn ensure_find_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_none() {
            let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find…"));
            self._subscriptions.push(cx.subscribe_in(
                &find,
                window,
                |e, input, ev: &InputEvent, w, cx| match ev {
                    InputEvent::Change => {
                        e.search.query = input.read(cx).value().to_string();
                        e.refresh_search(true, w, cx);
                    }
                    InputEvent::PressEnter { secondary } => {
                        e.step_match(if *secondary { -1 } else { 1 }, w, cx)
                    }
                    _ => {}
                },
            ));
            self.find_input = Some(find);
        }
        if self.replace_input.is_none() {
            let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace…"));
            self._subscriptions.push(cx.subscribe_in(
                &replace,
                window,
                |e, input, ev: &InputEvent, w, cx| match ev {
                    InputEvent::Change => {
                        e.search.replace_text = input.read(cx).value().to_string();
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => e.replace_current(w, cx),
                    _ => {}
                },
            ));
            self.replace_input = Some(replace);
        }
    }

    fn open_find(&mut self, with_replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ui.goto_open = false;
        self.ui.goto_error = None;
        self.ensure_find_inputs(window, cx);
        (self.search.open, self.search.replace_open) = (true, with_replace);
        let sel_len = self.doc.selection.end() - self.doc.selection.start();
        if (1..=200).contains(&sel_len) {
            let selected = self.doc.selected_text();
            if !selected.contains('\n') {
                self.search.query = selected.clone();
                if let Some(find) = &self.find_input {
                    find.update(cx, |i, cx| i.set_value(selected, window, cx));
                }
            }
        }
        self.recompute_search_matches();
        if let Some(find) = &self.find_input {
            find.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.search.open, self.ui.goto_open, self.ui.goto_error) = (false, true, None);
        if self.goto_input.is_none() {
            let goto = cx.new(|cx| InputState::new(window, cx).placeholder("Line or line:col…"));
            self._subscriptions.push(cx.subscribe_in(
                &goto,
                window,
                |e, _, ev: &InputEvent, w, cx| match ev {
                    InputEvent::PressEnter { .. } => e.submit_goto(w, cx),
                    InputEvent::Change if e.ui.goto_error.is_some() => {
                        e.ui.goto_error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ));
            self.goto_input = Some(goto);
        }
        if let Some(goto) = &self.goto_input {
            let cur = (self.doc.cursor_position().line + 1).to_string();
            goto.update(cx, |i, cx| {
                i.set_value(cur, window, cx);
                i.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn submit_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(goto) = self.goto_input.clone() else {
            return;
        };
        if let Some((line, col)) = parse_goto_target(goto.read(cx).value().trim()) {
            self.ui.goto_open = false;
            self.ui.goto_error = None;
            self.reveal_position(line, col, window, cx);
            self.focus(window, cx);
        } else {
            self.ui.goto_error = Some("Enter a line number, e.g. 42 or 42:10.");
            goto.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had = self.search.open || self.ui.goto_open;
        (
            self.search.open,
            self.search.active_match,
            self.ui.goto_open,
            self.ui.goto_error,
        ) = (false, None, false, None);
        self.search.matches.clear();
        if had {
            self.focus(window, cx);
        }
        cx.notify();
    }

    fn recompute_search_matches(&mut self) {
        if !self.search.open || self.search.query.is_empty() {
            self.search.matches.clear();
            self.search.active_match = None;
            return;
        }
        self.search.matches = find_matches(
            &self.doc.buffer,
            &self.search.query,
            self.search.case_sensitive,
            self.search.whole_word,
        );
        self.search.active_match = (!self.search.matches.is_empty()).then(|| {
            let c = self.doc.selection.start();
            self.search
                .matches
                .partition_point(|m| m.start < c)
                .min(self.search.matches.len() - 1)
        });
    }

    fn refresh_search(&mut self, jump: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.recompute_search_matches();
        if jump
            && let Some(r) = self
                .search
                .active_match
                .and_then(|i| self.search.matches.get(i))
                .cloned()
        {
            self.jump_to_match(r, window, cx);
        }
        cx.notify();
    }

    fn jump_to_match(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.doc.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        self.doc.goal_column = None;
        self.ensure_cursor_visible(true);
        self.reset_cursor_blink(window, cx);
    }

    fn step_match(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.matches.is_empty() {
            self.recompute_search_matches();
        }
        let len = self.search.matches.len();
        if len == 0 {
            return;
        }
        let next = match self.search.active_match {
            Some(i) => (i as isize + delta).rem_euclid(len as isize) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    len - 1
                }
            }
        };
        self.search.active_match = Some(next);
        self.jump_to_match(self.search.matches[next].clone(), window, cx);
        cx.notify();
    }

    fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        let idx = self.search.active_match.unwrap_or(0);
        let Some(range) = self.search.matches.get(idx).cloned() else {
            return;
        };
        let repl = self.search.replace_text.clone();
        self.doc.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        let delta = self.doc.insert_text(&repl, true);
        self.after_edit(&[delta], window, cx);
        if !self.search.matches.is_empty() {
            let next = if idx < self.search.matches.len() {
                idx
            } else {
                0
            };
            self.search.active_match = Some(next);
            self.jump_to_match(self.search.matches[next].clone(), window, cx);
            cx.notify();
        }
    }

    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() || self.search.matches.is_empty() {
            return;
        }
        let (matches, repl) = (
            self.search.matches.clone(),
            self.search.replace_text.clone(),
        );
        let deltas = self.doc.replace_all_matches(&matches, &repl);
        self.after_edit(&deltas, window, cx);
    }

    fn copy_selection(&self, cx: &mut Context<Self>) {
        let text = if self.doc.selection.is_empty() {
            format!(
                "{}\n",
                self.doc
                    .buffer
                    .line(self.doc.buffer.byte_to_line_col(self.doc.selection.head).0)
            )
        } else {
            self.doc.selected_text()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        self.copy_selection(cx);
        let d = if self.doc.selection.is_empty() {
            self.doc.delete_lines()
        } else {
            self.doc.backspace()
        };
        self.after_edit(&[d], window, cx);
    }

    fn paste_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        let text = cx.read_from_clipboard().and_then(|i| i.text()).or_else(|| {
            match clipboard::paste_content(cx) {
                Some(PasteContent::Text(t)) => Some(t),
                _ => None,
            }
        });
        if let Some(t) = text
            && !t.is_empty()
        {
            let d = self.doc.insert_text(&t, true);
            self.after_edit(&[d], window, cx);
        }
    }

    fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = event.keystroke.modifiers;
        let ctrl = m.control && !m.alt && !m.platform && !m.shift;
        let plain = !m.control && !m.alt && !m.platform;
        match event.keystroke.key.as_str() {
            "f" if ctrl => self.open_find(false, window, cx),
            "h" if ctrl => self.open_find(true, window, cx),
            "g" if ctrl => self.open_goto(window, cx),
            "f3" if plain && self.search.open => {
                self.step_match(if m.shift { -1 } else { 1 }, window, cx)
            }
            "escape" if plain && (self.search.open || self.ui.goto_open) => {
                self.close_overlays(window, cx)
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn try_nav_key(&mut self, ctrl: bool, shift: bool, key: &str, page_step: isize) -> bool {
        match key {
            "left" => self.doc.move_left(shift, ctrl),
            "right" => self.doc.move_right(shift, ctrl),
            "up" if !ctrl => self.doc.move_vertical(-1, shift),
            "down" if !ctrl => self.doc.move_vertical(1, shift),
            "home" => self.doc.move_home(shift, ctrl),
            "end" => self.doc.move_end(shift, ctrl),
            "pageup" if !ctrl => self.doc.move_vertical(-page_step, shift),
            "pagedown" if !ctrl => self.doc.move_vertical(page_step, shift),
            _ => return false,
        }
        true
    }

    fn try_edit_key(
        &mut self,
        ctrl: bool,
        alt: bool,
        shift: bool,
        key: &str,
    ) -> Option<Vec<EditDelta>> {
        let one = |d: EditDelta| Some(vec![d]);
        match (ctrl, alt, shift, key) {
            (true, false, false, "z") => Some(self.doc.undo()),
            (true, false, false, "y") | (true, false, true, "z") => Some(self.doc.redo()),
            (true, false, false, "/") => Some(self.doc.toggle_comment(self.language)),
            (true, false, false, "backspace") => one(self.doc.delete_word_left()),
            (true, false, false, "delete") => one(self.doc.delete_word_right()),
            (true, false, true, "k") => one(self.doc.delete_lines()),
            (true, false, true, "d") | (false, true, true, "down") => {
                one(self.doc.duplicate_selection_or_lines())
            }
            (false, true, false, "up" | "down") => {
                Some(self.doc.move_lines(key == "down").into_iter().collect())
            }
            (false, false, _, "enter") => one(self.doc.insert_newline_auto_indent()),
            (false, false, _, "backspace") => one(self.doc.backspace()),
            (false, false, _, "delete") => one(self.doc.delete_forward()),
            _ => None,
        }
    }

    fn on_surface_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if !self.ui.composition.is_empty() || m.platform {
            return;
        }

        let page_step =
            self.geometry
                .as_ref()
                .map_or(20, |g| g.visible_rows_count.saturating_sub(2).max(1)) as isize;
        match (m.control, m.alt, m.shift, key) {
            (true, false, false, "a") => {
                self.doc.select_all();
                self.reset_cursor_blink(window, cx);
                cx.notify();
            }
            (true, false, false, "c") => self.copy_selection(cx),
            (true, false, false, "x") => self.cut_selection(window, cx),
            (true, false, false, "v") => self.paste_clipboard(window, cx),
            (true, false, false, "l") => {
                self.doc.select_line();
                self.ensure_cursor_visible(false);
                cx.notify();
            }
            (false, true, false, "z") => self.toggle_soft_wrap(cx),
            (false, true, true, "z") => self.toggle_whitespace(cx),
            (false, false, _, "escape") if !self.search.open && !self.ui.goto_open => {
                if !self.doc.selection.is_empty() {
                    self.doc.collapse_selection();
                    self.reset_cursor_blink(window, cx);
                    cx.notify();
                }
            }
            (ctrl, false, shift, k) if self.try_nav_key(ctrl, shift, k, page_step) => {
                self.ensure_cursor_visible(false);
                self.reset_cursor_blink(window, cx);
                cx.notify();
            }
            (ctrl, alt, shift, k) => {
                if self.is_read_only() {
                    let is_edit = matches!(
                        (ctrl, alt, shift, k),
                        (true, false, false, "z" | "y" | "/" | "backspace" | "delete")
                            | (true, false, true, "z" | "k" | "d")
                            | (false, true, true, "down")
                            | (false, true, false, "up" | "down")
                            | (false, false, _, "enter" | "backspace" | "delete")
                    );
                    if !is_edit {
                        return;
                    }
                } else if let Some(deltas) = self.try_edit_key(ctrl, alt, shift, k) {
                    self.after_edit(&deltas, window, cx);
                } else {
                    return;
                }
            }
        }
        cx.stop_propagation();
    }

    fn set_scrollbar_pos(
        &mut self,
        vertical: bool,
        bar: ScrollbarMetrics,
        pos: Point<Pixels>,
        offset: f32,
    ) {
        let (p, origin, thumb, track) = if vertical {
            (
                pos.y,
                bar.track.top(),
                bar.thumb.size.height,
                bar.track.size.height,
            )
        } else {
            (
                pos.x,
                bar.track.left(),
                bar.thumb.size.width,
                bar.track.size.width,
            )
        };
        let travel = (f32::from(track) - f32::from(thumb)).max(1.0);
        let scroll =
            ((f32::from(p - origin) - offset).clamp(0.0, travel) / travel) * bar.max_scroll;
        if vertical {
            self.ui.scroll_y = scroll;
        } else {
            self.ui.scroll_x = scroll;
        }
    }

    fn hit_scrollbar(&mut self, vertical: bool, bar: ScrollbarMetrics, pos: Point<Pixels>) -> bool {
        if !bar.track.contains(&pos) {
            return false;
        }
        let offset = if bar.thumb.contains(&pos) {
            f32::from(if vertical {
                pos.y - bar.thumb.top()
            } else {
                pos.x - bar.thumb.left()
            })
        } else {
            let half = f32::from(if vertical {
                bar.thumb.size.height
            } else {
                bar.thumb.size.width
            }) * 0.5;
            self.set_scrollbar_pos(vertical, bar, pos, half);
            half
        };
        self.ui.scrollbar_drag = Some(ScrollbarDrag {
            vertical,
            pointer_offset: offset,
        });
        true
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        let closed_goto = std::mem::take(&mut self.ui.goto_open);
        if closed_goto {
            self.ui.goto_error = None;
        }
        window.focus(&self.focus_handle);
        let Some((v_bar, h_bar)) = self
            .geometry
            .as_ref()
            .map(|g| (g.v_scrollbar, g.h_scrollbar))
        else {
            if closed_goto {
                cx.notify();
            }
            return;
        };
        if v_bar.is_some_and(|b| self.hit_scrollbar(true, b, event.position))
            || h_bar.is_some_and(|b| self.hit_scrollbar(false, b, event.position))
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let Some(g) = &self.geometry else {
            return;
        };
        if g.is_in_gutter(event.position) {
            let line = g.line_at_y(
                event.position.y,
                &self.doc.buffer,
                self.ui.scroll_y,
                self.ui.soft_wrap,
                &self.layout,
            );
            let anchor = if event.modifiers.shift {
                self.doc
                    .buffer
                    .byte_to_line_col(self.doc.selection.anchor)
                    .0
            } else {
                line
            };
            self.select_line_span(anchor, line);
            self.ui.selecting = Some(DragMode::Line {
                anchor_line: anchor,
            });
        } else {
            let byte = g.byte_at_point(
                event.position,
                &self.doc.buffer,
                self.ui.scroll_x,
                self.ui.scroll_y,
                self.ui.soft_wrap,
                &self.layout,
            );
            match event.click_count {
                2 => {
                    let r = self.doc.buffer.word_range_at(byte);
                    (self.doc.selection, self.doc.goal_column) = (
                        Selection {
                            anchor: r.start,
                            head: r.end,
                        },
                        None,
                    );
                    self.ui.selecting = Some(DragMode::Word {
                        anchor_start: r.start,
                        anchor_end: r.end,
                    });
                }
                3.. => {
                    let line = self.doc.buffer.byte_to_line_col(byte).0;
                    self.select_line_span(line, line);
                    self.ui.selecting = Some(DragMode::Line { anchor_line: line });
                }
                _ => {
                    self.doc.move_head_to(byte, event.modifiers.shift);
                    self.doc.goal_column = None;
                    self.ui.selecting = Some(DragMode::Char);
                }
            }
        }
        self.reset_cursor_blink(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left)
            && (self.ui.selecting.take().is_some() | self.ui.scrollbar_drag.take().is_some())
        {
            cx.notify();
        }
        if let Some(drag) = self.ui.scrollbar_drag {
            if let Some(bar) = self.geometry.as_ref().and_then(|g| {
                if drag.vertical {
                    g.v_scrollbar
                } else {
                    g.h_scrollbar
                }
            }) {
                self.set_scrollbar_pos(drag.vertical, bar, event.position, drag.pointer_offset);
                cx.notify();
            }
            return;
        }
        let Some(g) = &self.geometry else {
            return;
        };
        if let Some(mode) = self.ui.selecting {
            if event.position.y < g.bounds.top() {
                self.ui.scroll_y = (self.ui.scroll_y
                    - f32::from(g.bounds.top() - event.position.y).min(g.line_height * 2.0))
                .max(0.0);
            } else if event.position.y > g.bounds.bottom() {
                self.ui.scroll_y = (self.ui.scroll_y
                    + f32::from(event.position.y - g.bounds.bottom()).min(g.line_height * 2.0))
                .min(g.max_scroll_y);
            }
            let byte = g.byte_at_point(
                event.position,
                &self.doc.buffer,
                self.ui.scroll_x,
                self.ui.scroll_y,
                self.ui.soft_wrap,
                &self.layout,
            );
            match mode {
                DragMode::Char => self.doc.selection.head = byte,
                DragMode::Word {
                    anchor_start,
                    anchor_end,
                } => {
                    let r = self.doc.buffer.word_range_at(byte);
                    self.doc.selection = if byte < anchor_start {
                        Selection {
                            anchor: anchor_end,
                            head: r.start,
                        }
                    } else {
                        Selection {
                            anchor: anchor_start,
                            head: r.end.max(anchor_end),
                        }
                    };
                }
                DragMode::Line { anchor_line } => {
                    let line = g.line_at_y(
                        event.position.y,
                        &self.doc.buffer,
                        self.ui.scroll_y,
                        self.ui.soft_wrap,
                        &self.layout,
                    );
                    self.select_line_span(anchor_line, line);
                }
            }
            cx.notify();
            return;
        }
        let (hv, hh, hg) = (
            g.v_scrollbar
                .is_some_and(|b| b.track.contains(&event.position)),
            g.h_scrollbar
                .is_some_and(|b| b.track.contains(&event.position)),
            g.is_in_gutter(event.position),
        );
        if (hv, hh, hg)
            != (
                self.ui.hover_v_scrollbar,
                self.ui.hover_h_scrollbar,
                self.ui.hover_gutter,
            )
        {
            (
                self.ui.hover_v_scrollbar,
                self.ui.hover_h_scrollbar,
                self.ui.hover_gutter,
            ) = (hv, hh, hg);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.ui.selecting.take().is_some() || self.ui.scrollbar_drag.take().is_some() {
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let lh = self
            .geometry
            .as_ref()
            .map_or(TerminalFont::global(cx).line_height_px(), |g| g.line_height);
        let delta = event.delta.pixel_delta(px(lh * 3.0));
        let (max_y, max_x) = self
            .geometry
            .as_ref()
            .map_or((0.0, 0.0), |g| (g.max_scroll_y, g.max_scroll_x));
        if event.modifiers.shift && !self.ui.soft_wrap {
            let dx = if delta.y != px(0.0) { delta.y } else { delta.x };
            self.ui.scroll_x = (self.ui.scroll_x - f32::from(dx)).clamp(0.0, max_x);
        } else {
            if delta.y != px(0.0) {
                self.ui.scroll_y = (self.ui.scroll_y - f32::from(delta.y)).clamp(0.0, max_y);
            }
            if delta.x != px(0.0) && !self.ui.soft_wrap {
                self.ui.scroll_x = (self.ui.scroll_x - f32::from(delta.x)).clamp(0.0, max_x);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn select_line_span(&mut self, anchor_line: usize, current_line: usize) {
        let (lo, hi) = (anchor_line.min(current_line), anchor_line.max(current_line));
        let (s, e) = (
            self.doc.buffer.line_full_range(lo).start,
            self.doc.buffer.line_full_range(hi).end,
        );
        self.doc.selection = if current_line >= anchor_line {
            Selection { anchor: s, head: e }
        } else {
            Selection { anchor: e, head: s }
        };
        self.doc.goal_column = None;
    }

    fn cached_selected_char_count(&mut self) -> usize {
        let key = (
            self.doc.buffer.version(),
            self.doc.selection.start(),
            self.doc.selection.end(),
        );
        if (
            self.ui.selected_chars_cache.0,
            self.ui.selected_chars_cache.1,
            self.ui.selected_chars_cache.2,
        ) != key
        {
            self.ui.selected_chars_cache = (key.0, key.1, key.2, self.doc.selected_char_count());
        }
        self.ui.selected_chars_cache.3
    }

    // --- Chrome rendering helpers ---

    fn bar_shell(&self, id: &'static str, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme::edge())
            .bg(theme::floor())
            .font_family(chrome::CHROME_FONT)
            .on_action(
                cx.listener(|e, _: &gpui_component::input::Escape, w, cx| e.close_overlays(w, cx)),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let relative = self
            .path
            .strip_prefix(&self.project)
            .unwrap_or(&self.path)
            .to_path_buf();
        let parent = relative
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| format!("{}/", p.to_string_lossy().replace('\\', "/")));
        let (dirty, saving) = (self.is_dirty(), self.ui.saving);
        let can_save = dirty && !saving && !self.ui.loading && !self.ui.saves_locked;

        div()
            .id("file-editor-header")
            .h(px(36.0))
            .flex_shrink_0()
            .pl(px(12.0))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme::edge())
            .bg(theme::canvas())
            .font_family(chrome::CHROME_FONT)
            .text_color(theme::bone())
            .child(
                img(crate::assets::project_icon(&self.path, false, false))
                    .size(px(16.0))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .id("editor-breadcrumb")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .tooltip(lazy_tooltip(move || {
                        SharedString::from(relative.display().to_string())
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .overflow_hidden()
                            .when_some(parent, |r, dir| {
                                r.child(
                                    div()
                                        .text_size(px(chrome::TITLEBAR_TEXT_SIZE))
                                        .text_color(theme::ash())
                                        .truncate()
                                        .child(dir),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(chrome::CHROME_TEXT_SIZE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::bone())
                                    .child(self.title()),
                            ),
                    )
                    .when(dirty || saving, |r| {
                        r.child(
                            detail_text(if saving { "Saving…" } else { "Modified" })
                                .flex_shrink_0()
                                .text_color(if saving {
                                    theme::ash()
                                } else {
                                    theme::modified()
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        tool_icon(
                            "editor-find-btn",
                            "icons/search.svg",
                            "Find (Ctrl+F)",
                            self.search.open,
                        )
                        .on_click(cx.listener(|e, _, w, cx| {
                            if e.search.open {
                                e.close_overlays(w, cx);
                            } else {
                                e.open_find(false, w, cx);
                            }
                        })),
                    )
                    .child(
                        tool_button(
                            "editor-wrap-btn",
                            "Wrap",
                            "Toggle word wrap (Alt+Z)",
                            self.ui.soft_wrap,
                            true,
                        )
                        .on_click(cx.listener(|e, _, w, cx| {
                            e.toggle_soft_wrap(cx);
                            e.focus(w, cx);
                        })),
                    )
                    .when(self.snapshot.is_some(), |toolbar| {
                        toolbar.child(
                            tool_icon(
                                "editor-whitespace-btn",
                                "icons/whitespace.svg",
                                if self.ui.show_whitespace {
                                    "Hide whitespace (Alt+Shift+Z)"
                                } else {
                                    "Show whitespace (Alt+Shift+Z)"
                                },
                                self.ui.show_whitespace,
                            )
                            .on_click(cx.listener(|e, _, w, cx| {
                                e.toggle_whitespace(cx);
                                e.focus(w, cx);
                            })),
                        )
                    })
                    .child(
                        tool_icon(
                            "editor-reload-btn",
                            "icons/refresh.svg",
                            "Reload from disk",
                            false,
                        )
                        .on_click(cx.listener(|e, _, w, cx| {
                            e.request_reload(w, cx);
                            if !e.ui.prompt_pending {
                                e.focus(w, cx);
                            }
                        })),
                    )
                    .child(
                        tool_button(
                            "editor-save-btn",
                            if saving { "Saving…" } else { "Save" },
                            "Save file (Ctrl+S)",
                            can_save,
                            can_save,
                        )
                        .on_click_if(
                            can_save,
                            cx.listener(|e, _, w, cx| {
                                e.focus(w, cx);
                                e.save(w, cx);
                            }),
                        ),
                    ),
            )
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.search.open {
            return None;
        }
        let (find_input, replace_input) = (self.find_input.as_ref()?, self.replace_input.as_ref()?);
        let count = self.search.matches.len();
        let status = if self.search.query.is_empty() {
            String::new()
        } else if count == 0 {
            "No results".into()
        } else {
            format!("{} of {}", self.search.active_match.unwrap_or(0) + 1, count)
        };
        let can_replace = count > 0 && !self.is_read_only();

        Some(
            self.bar_shell("editor-find-bar", cx)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            tool_icon(
                                "find-toggle-replace",
                                if self.search.replace_open {
                                    "icons/chevron-down.svg"
                                } else {
                                    "icons/chevron-right.svg"
                                },
                                "Toggle replace (Ctrl+H)",
                                self.search.replace_open,
                            )
                            .on_click(cx.listener(|e, _, w, cx| {
                                e.search.replace_open = !e.search.replace_open;
                                if e.search.replace_open
                                    && let Some(r) = &e.replace_input
                                {
                                    r.update(cx, |i, cx| i.focus(w, cx));
                                }
                                cx.notify();
                            })),
                        )
                        .child(bar_input(find_input, 260.0))
                        .child(
                            tool_icon(
                                "find-case-toggle",
                                "icons/case-sensitive.svg",
                                "Match case",
                                self.search.case_sensitive,
                            )
                            .on_click(cx.listener(|e, _, w, cx| {
                                e.search.case_sensitive = !e.search.case_sensitive;
                                e.refresh_search(true, w, cx);
                            })),
                        )
                        .child(
                            tool_button(
                                "find-word-toggle",
                                "ab",
                                "Match whole word",
                                self.search.whole_word,
                                true,
                            )
                            .on_click(cx.listener(|e, _, w, cx| {
                                e.search.whole_word = !e.search.whole_word;
                                e.refresh_search(true, w, cx);
                            })),
                        )
                        .child(
                            detail_text(status)
                                .min_w(px(64.0))
                                .when(count == 0 && !self.search.query.is_empty(), |el| {
                                    el.text_color(theme::error())
                                }),
                        )
                        .child(
                            tool_icon(
                                "find-prev-btn",
                                "icons/chevron-up.svg",
                                "Previous match (Shift+Enter)",
                                false,
                            )
                            .on_click(cx.listener(|e, _, w, cx| e.step_match(-1, w, cx))),
                        )
                        .child(
                            tool_icon(
                                "find-next-btn",
                                "icons/chevron-down.svg",
                                "Next match (Enter)",
                                false,
                            )
                            .on_click(cx.listener(|e, _, w, cx| e.step_match(1, w, cx))),
                        )
                        .child(div().flex_1())
                        .child(
                            tool_icon("find-close-btn", "icons/close.svg", "Close (Escape)", false)
                                .on_click(cx.listener(|e, _, w, cx| e.close_overlays(w, cx))),
                        ),
                )
                .when(self.search.replace_open, |bar| {
                    bar.child(
                        div()
                            .pl(px(30.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(bar_input(replace_input, 260.0))
                            .child(
                                tool_button(
                                    "replace-one-btn",
                                    "Replace",
                                    "Replace current match (Enter)",
                                    false,
                                    can_replace,
                                )
                                .on_click_if(
                                    can_replace,
                                    cx.listener(|e, _, w, cx| e.replace_current(w, cx)),
                                ),
                            )
                            .child(
                                tool_button(
                                    "replace-all-btn",
                                    "Replace all",
                                    "Replace all matches",
                                    false,
                                    can_replace,
                                )
                                .on_click_if(
                                    can_replace,
                                    cx.listener(|e, _, w, cx| e.replace_all(w, cx)),
                                ),
                            ),
                    )
                }),
        )
    }

    fn render_goto_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.ui.goto_open {
            return None;
        }
        let goto_input = self.goto_input.as_ref()?;
        let has_error = self.ui.goto_error.is_some();
        Some(
            self.bar_shell("editor-goto-bar", cx)
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(chrome::TITLEBAR_TEXT_SIZE))
                        .text_color(theme::ash())
                        .child("Go to line:"),
                )
                .child(
                    div().w(px(160.0)).min_w(px(140.0)).flex_shrink().child(
                        Input::new(goto_input)
                            .h(px(26.0))
                            .font_family(chrome::CHROME_FONT)
                            .text_size(px(12.0))
                            .when(has_error, |i| i.border_color(theme::error())),
                    ),
                )
                .child(match self.ui.goto_error {
                    Some(err) => detail_text(err).text_color(theme::error()),
                    None => {
                        detail_text(format!("1–{} (or line:col)", self.doc.buffer.line_count()))
                    }
                })
                .child(
                    tool_button("goto-submit-btn", "Jump", "Go to line (Enter)", false, true)
                        .on_click(cx.listener(|e, _, w, cx| e.submit_goto(w, cx))),
                )
                .child(div().flex_1())
                .child(
                    tool_icon("goto-close-btn", "icons/close.svg", "Close (Escape)", false)
                        .on_click(cx.listener(|e, _, w, cx| e.close_overlays(w, cx))),
                ),
        )
    }

    fn render_status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (pos, line_count) = (self.doc.cursor_position(), self.doc.buffer.line_count());
        let cursor_label = if self.doc.selection.is_empty() {
            format!("Ln {}, Col {}", pos.line + 1, pos.character + 1)
        } else {
            let chars = self.cached_selected_char_count();
            let (f, l) = self.doc.selected_line_bounds();
            if l > f {
                format!(
                    "Ln {}, Col {} ({} lines, {chars} selected)",
                    pos.line + 1,
                    pos.character + 1,
                    l - f + 1
                )
            } else {
                format!(
                    "Ln {}, Col {} ({chars} selected)",
                    pos.line + 1,
                    pos.character + 1
                )
            }
        };
        let indent_label = match self.doc.indent.label() {
            std::borrow::Cow::Borrowed(s) => SharedString::new_static(s),
            std::borrow::Cow::Owned(s) => SharedString::from(s),
        };
        let eol = self
            .snapshot
            .as_ref()
            .map_or("LF", |s| match s.line_ending {
                LineEnding::Lf => "LF",
                LineEnding::CrLf => "CRLF",
            });
        let enc = if self.snapshot.as_ref().is_some_and(|s| s.bom) {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };

        div()
            .id("file-editor-status")
            .h(px(26.0))
            .flex_shrink_0()
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .border_t_1()
            .border_color(theme::edge())
            .bg(theme::floor())
            .font_family(chrome::CHROME_FONT)
            .text_size(px(chrome::DETAIL_TEXT_SIZE))
            .text_color(theme::ash())
            .child(status_pill(
                "status-cursor-pos",
                cursor_label,
                "Go to line (Ctrl+G)",
                cx.listener(|e, _, w, cx| e.open_goto(w, cx)),
            ))
            .child(div().child(format!(
                "{line_count} {}",
                if line_count == 1 { "line" } else { "lines" }
            )))
            .child(div().flex_1())
            .child(status_pill(
                "status-indent",
                indent_label,
                "Cycle indentation (Spaces: 2 / Spaces: 4 / Tabs: 4)",
                cx.listener(|e, _, _, cx| {
                    e.doc.indent = e.doc.indent.cycle();
                    cx.notify();
                }),
            ))
            .child(div().child(eol))
            .child(div().child(enc))
            .child(status_pill(
                "status-wrap",
                if self.ui.soft_wrap {
                    "Wrap: On"
                } else {
                    "Wrap: Off"
                },
                "Toggle word wrap (Alt+Z)",
                cx.listener(|e, _, _, cx| e.toggle_soft_wrap(cx)),
            ))
            .child(
                div()
                    .text_color(theme::bone())
                    .child(syntax::language_display_name(self.language)),
            )
    }
}

fn bar_input(input: &Entity<InputState>, width: f32) -> gpui::Div {
    div().w(px(width)).min_w(px(140.0)).flex_shrink().child(
        Input::new(input)
            .h(px(26.0))
            .font_family(chrome::CHROME_FONT)
            .text_size(px(12.0)),
    )
}

fn tool_icon(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    icon_button(id, icon, 14.0, 24.0, true)
        .when(active, |el| {
            el.bg(theme::selection()).border_color(theme::edge())
        })
        .tooltip(text_tooltip(tip))
}

fn tool_button(
    id: &'static str,
    label: &'static str,
    tip: &'static str,
    active: bool,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    button(id, label, ButtonVariant::Secondary, 24.0, 8.0, enabled)
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .when(active, |el| {
            el.bg(theme::selection()).border_color(theme::edge_hard())
        })
        .when(!active, |el| {
            el.border_color(theme::edge_soft()).text_color(theme::ash())
        })
        .tooltip(text_tooltip(tip))
}

fn status_pill(
    id: &'static str,
    label: impl Into<SharedString>,
    tip: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group(id)
        .cursor_pointer()
        .px(px(4.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .hover(|el| el.bg(theme::panel_hover()))
        .tooltip(text_tooltip(tip))
        .on_click(on_click)
        .child(hover_label(id, label.into()))
}

fn parse_goto_target(raw: &str) -> Option<(u32, Option<u32>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((l, c)) = trimmed.split_once(':') {
        Some((
            l.trim().parse::<u32>().ok()?.max(1),
            Some(c.trim().parse::<u32>().ok()?.max(1)),
        ))
    } else {
        Some((trimmed.parse::<u32>().ok()?.max(1), None))
    }
}

fn utf16_byte_range(text: &str, range: Range<usize>) -> Range<usize> {
    let (mut s, mut e, mut u) = (text.len(), text.len(), 0usize);
    for (b, ch) in text.char_indices() {
        if u >= range.start && s == text.len() {
            s = b;
        }
        if u >= range.end {
            e = b;
            break;
        }
        u += ch.len_utf16();
    }
    if range.start >= u {
        s = text.len();
    }
    if range.end >= u {
        e = text.len();
    }
    s.min(e)..e
}

impl EntityInputHandler for FileEditor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (s, e) = (
            self.doc.buffer.utf16_to_byte(range_utf16.start),
            self.doc
                .buffer
                .utf16_to_byte(range_utf16.end.max(range_utf16.start)),
        );
        *actual_range = Some(self.doc.buffer.byte_to_utf16(s)..self.doc.buffer.byte_to_utf16(e));
        Some(self.doc.buffer.slice_to_string(s..e))
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled && self.is_read_only() {
            return None;
        }
        Some(UTF16Selection {
            range: self.doc.buffer.byte_to_utf16(self.doc.selection.start())
                ..self.doc.buffer.byte_to_utf16(self.doc.selection.end()),
            reversed: self.doc.selection.reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.ui.composition.is_empty()).then(|| {
            let base = self.doc.buffer.byte_to_utf16(self.doc.selection.start());
            base..base + self.ui.composition.encode_utf16().count()
        })
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.ui.composition.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        let marked = self.marked_text_range(window, cx);
        self.ui.composition.clear();
        if range_utf16.is_none()
            && marked.is_none()
            && let Some(deltas) = self.doc.type_delimiter(text)
        {
            self.after_edit(&deltas, window, cx);
            return;
        }
        let delta = if let Some(r) = range_utf16
            && marked.as_ref() != Some(&r)
        {
            let (s, e) = (
                self.doc.buffer.utf16_to_byte(r.start),
                self.doc.buffer.utf16_to_byte(r.end.max(r.start)),
            );
            self.doc.replace_range_for_ime(s..e, text)
        } else {
            self.doc.insert_text(text, false)
        };
        self.after_edit(&[delta], window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        let bytes = range_utf16
            .map(|r| {
                let base = self.doc.buffer.byte_to_utf16(self.doc.selection.start());
                utf16_byte_range(
                    &self.ui.composition,
                    r.start.saturating_sub(base)..r.end.saturating_sub(base),
                )
            })
            .unwrap_or(0..self.ui.composition.len());
        self.ui.composition.replace_range(bytes, new_text);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.geometry.as_ref().map(|g| g.cursor_bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let g = self.geometry.as_ref()?;
        let b = g.byte_at_point(
            point,
            &self.doc.buffer,
            self.ui.scroll_x,
            self.ui.scroll_y,
            self.ui.soft_wrap,
            &self.layout,
        );
        Some(self.doc.buffer.byte_to_utf16(self.doc.buffer.clamp_byte(b)))
    }
}

impl EventEmitter<FileEditorEvent> for FileEditor {}

impl Render for FileEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.snapshot.is_some();
        let (header, find_bar, goto_bar) = (
            self.render_header(cx),
            self.render_find_bar(cx),
            self.render_goto_bar(cx),
        );
        let status_bar = ready.then(|| self.render_status_bar(cx));

        div()
            .id("file-editor")
            .key_context("FileEditor")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme::canvas())
            .on_action(cx.listener(|e, _: &SaveFile, w, cx| e.save(w, cx)))
            .on_key_down(cx.listener(Self::on_root_key_down))
            .child(header)
            .when_some(find_bar, |v, b| v.child(b))
            .when_some(goto_bar, |v, b| v.child(b))
            .child(if ready {
                div()
                    .id("file-editor-surface")
                    .key_context(SURFACE_CONTEXT)
                    .track_focus(&self.focus_handle)
                    .tab_index(0)
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .cursor(
                        if self.ui.hover_v_scrollbar
                            || self.ui.hover_h_scrollbar
                            || self.ui.hover_gutter
                        {
                            CursorStyle::Arrow
                        } else {
                            CursorStyle::IBeam
                        },
                    )
                    .on_action(cx.listener(|e, _: &Indent, w, cx| {
                        if !e.is_read_only() {
                            let d = e.doc.indent_selection();
                            e.after_edit(&d, w, cx);
                        }
                    }))
                    .on_action(cx.listener(|e, _: &Outdent, w, cx| {
                        if !e.is_read_only() {
                            let d = e.doc.outdent_selection();
                            e.after_edit(&d, w, cx);
                        }
                    }))
                    .on_key_down(cx.listener(Self::on_surface_key_down))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_scroll_wheel(cx.listener(Self::on_scroll))
                    .child(EditorElement {
                        editor: cx.entity(),
                    })
                    .into_any_element()
            } else {
                pane_placeholder(if self.ui.loading {
                    "Opening file…"
                } else {
                    "This file could not be opened."
                })
                .into_any_element()
            })
            .when_some(self.ui.error.as_ref(), |view, error| {
                let conflict = *error == FileError::Conflict;
                view.child(
                    div()
                        .flex_shrink_0()
                        .px(px(chrome::CONTENT_INSET))
                        .py(px(chrome::INSET))
                        .flex()
                        .items_center()
                        .gap(px(chrome::GAP))
                        .bg(theme::error_wash())
                        .font_family(chrome::CHROME_FONT)
                        .text_size(px(chrome::CONTROL_TEXT_SIZE))
                        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                        .text_color(theme::error())
                        .child(div().flex_1().min_w_0().child(error.to_string()))
                        .child(
                            action_button(
                                "recover-file",
                                if conflict {
                                    "Reload from disk"
                                } else {
                                    "Retry"
                                },
                                true,
                            )
                            .on_click(cx.listener(
                                move |e, _, w, cx| {
                                    if conflict || (e.ui.error_during_load && e.snapshot.is_some())
                                    {
                                        e.request_reload(w, cx);
                                    } else if e.snapshot.is_some() {
                                        e.save(w, cx);
                                    } else {
                                        e.load(w, cx);
                                    }
                                },
                            )),
                        ),
                )
            })
            .when_some(status_bar, |v, b| v.child(b))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, MouseDownEvent, MouseMoveEvent, TestAppContext, point};

    use super::*;
    use crate::services::test_support::TestDir;

    #[gpui::test]
    async fn direct_typing_pairs_delimiters_in_a_plain_text_editor(cx: &mut TestAppContext) {
        let dir = TestDir::new("file-editor-pairs");
        let file = dir.join("sample.txt");
        std::fs::write(&file, "plain").unwrap();
        cx.update(FileEditor::initialize);
        let root = dir.0.clone();
        let (editor, vcx) = cx.add_window_view(move |w, cx| FileEditor::open(root, file, w, cx));
        vcx.run_until_parked();
        vcx.update_window_entity(&editor, |e, w, cx| {
            assert!(e.snapshot.is_some());
            assert!(e.language.is_none());
            e.focus(w, cx);
            e.doc.selection = Selection::caret("plain".len());
            e.replace_text_in_range(None, "(", w, cx);
            assert_eq!(e.doc.buffer.to_string_lossy_joined(), "plain()");
            assert_eq!(e.doc.selection, Selection::caret("plain(".len()));
        });

        vcx.simulate_keystrokes("backspace");
        vcx.update_window_entity(&editor, |e, w, cx| {
            assert_eq!(e.doc.buffer.to_string_lossy_joined(), "plain");
            e.replace_text_in_range(None, "(", w, cx);
            e.replace_text_in_range(None, ")", w, cx);
            assert_eq!(e.doc.buffer.to_string_lossy_joined(), "plain()");
            assert_eq!(e.doc.selection, Selection::caret("plain()".len()));
        });
        vcx.simulate_keystrokes("ctrl-z");
        vcx.update_window_entity(&editor, |e, _, _| {
            assert_eq!(e.doc.buffer.to_string_lossy_joined(), "plain");
        });
    }

    #[gpui::test]
    async fn whitespace_shortcut_changes_only_editor_view(cx: &mut TestAppContext) {
        let dir = TestDir::new("file-editor-whitespace");
        let file = dir.join("sample.cpp");
        let original = "void main() {\n\treturn;  \n}\n";
        std::fs::write(&file, original).unwrap();

        cx.update(FileEditor::initialize);
        let root = dir.0.clone();
        let (editor, vcx) = cx.add_window_view(move |w, cx| FileEditor::open(root, file, w, cx));
        vcx.run_until_parked();
        vcx.update_window_entity(&editor, |e, w, cx| {
            assert!(e.snapshot.is_some());
            assert!(!e.ui.show_whitespace);
            e.focus(w, cx);
        });

        for expected in [true, false] {
            vcx.simulate_keystrokes("alt-shift-z");
            vcx.update_window_entity(&editor, |e, _, _| {
                assert_eq!(e.ui.show_whitespace, expected);
                assert_eq!(e.doc.buffer.to_string_lossy_joined(), original);
                assert!(!e.is_dirty());
            });
        }
    }

    #[gpui::test]
    async fn editor_clears_stuck_drag_handles_goto_error_and_dismisses_goto_on_surface_click(
        cx: &mut TestAppContext,
    ) {
        let dir = TestDir::new("file-editor-ux");
        let file = dir.join("sample.rs");
        std::fs::write(&file, "fn main() {\n    println!(\"hi\");\n}\n").unwrap();

        cx.update(FileEditor::initialize);
        let root = dir.0.clone();
        let path = file.clone();
        let (editor, vcx) = cx.add_window_view(move |w, cx| FileEditor::open(root, path, w, cx));
        vcx.run_until_parked();

        vcx.update_window_entity(&editor, |e, w, cx| {
            // Mouse-move without Left button clears stuck selection and scrollbar drag.
            e.ui.selecting = Some(DragMode::Char);
            e.ui.scrollbar_drag = Some(ScrollbarDrag {
                vertical: true,
                pointer_offset: 4.0,
            });
            let move_ev = MouseMoveEvent {
                position: point(px(10.0), px(10.0)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            };
            e.on_mouse_move(&move_ev, w, cx);
            assert!(e.ui.selecting.is_none());
            assert!(e.ui.scrollbar_drag.is_none());

            // Invalid Go-To-Line shows error feedback and keeps input focused.
            e.open_goto(w, cx);
            e.goto_input
                .as_ref()
                .unwrap()
                .update(cx, |i, cx| i.set_value("not-a-line", w, cx));
            e.submit_goto(w, cx);
            assert!(e.ui.goto_open);
            assert!(e.ui.goto_error.is_some());

            // Clicking back into the surface dismisses Go-To-Line and focuses editor.
            let down_ev = MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(20.0), px(20.0)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            e.on_mouse_down(&down_ev, w, cx);
            assert!(!e.ui.goto_open);
            assert!(e.ui.goto_error.is_none());
            assert!(e.focus_handle.is_focused(w));
        });

        // Verify FileEditor surface is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        let mut saw_surface = false;
        for _ in 0..8 {
            vcx.update(|w, _| w.focus_next());
            vcx.update_window_entity(&editor, |e, w, _| {
                saw_surface |= e.focus_handle.is_focused(w);
            });
        }
        assert!(saw_surface, "FileEditor surface must be reachable via Tab");
    }
}
