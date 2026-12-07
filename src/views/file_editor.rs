//! Native GPUI code editor with virtualized line rendering, async tree-sitter
//! syntax highlighting, find & replace, go to line, soft wrap, and undo/redo.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, FontWeight, IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollWheelEvent, Subscription, Task,
    UTF16Selection, Window, actions, div, img, prelude::*, px, svg,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Theme, ThemeMode};

use super::controls::{FocusVisible, hover_label};
use super::terminal_manager::text_tooltip;
use crate::services::accessibility;
use crate::services::clipboard::{self, PasteContent};
use crate::services::keymap::Shortcut;
use crate::services::project_files::{self, FileError, FileSnapshot, LineEnding};
use crate::services::terminal_font::TerminalFont;
use crate::syntax::{self, DocumentHighlights};
use crate::theme;
use crate::theme::terminal_manager as chrome;

#[path = "file_editor/buffer.rs"]
mod buffer;
#[path = "file_editor/element.rs"]
mod element;
#[path = "file_editor/highlight.rs"]
mod highlight;

use buffer::{EditDelta, EditorDoc, Position, Selection, find_matches};
use element::{EditorElement, EditorGeometry, LayoutCache, TOP_PAD};
use highlight::EditorSyntax;

actions!(file_editor, [SaveFile, Indent, Outdent]);

const SURFACE_CONTEXT: &str = "FileEditorSurface";

const SYNTAX_DEBOUNCE_LARGE: Duration = Duration::from_millis(45);
const SYNTAX_LARGE_THRESHOLD_BYTES: usize = 48 * 1024;
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(530);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileEditorEvent {
    Changed,
    Saved,
    CloseReady,
}

struct Source {
    project: PathBuf,
    path: PathBuf,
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
struct ScrollbarDrag {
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

fn editor_language(path: &Path) -> Option<&'static str> {
    syntax::language_for_path(path)
}

pub(crate) struct FileEditor {
    source: Source,
    language: Option<&'static str>,
    focus_handle: FocusHandle,
    doc: EditorDoc,
    syntax: EditorSyntax,
    layout: LayoutCache,
    geometry: Option<EditorGeometry>,
    soft_wrap: bool,
    scroll_x: f32,
    scroll_y: f32,
    cursor_visible: bool,
    composition: String,
    composition_selection: Range<usize>,
    selecting: Option<DragMode>,
    v_scrollbar_drag: Option<ScrollbarDrag>,
    h_scrollbar_drag: Option<ScrollbarDrag>,
    hover_v_scrollbar: bool,
    hover_h_scrollbar: bool,
    search: SearchState,
    find_input: Option<Entity<InputState>>,
    replace_input: Option<Entity<InputState>>,
    goto_open: bool,
    goto_input: Option<Entity<InputState>>,
    snapshot: Option<FileSnapshot>,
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
    syntax_trailing_edits: Vec<(u64, EditDelta)>,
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
        super::shortcuts::bind(cx, Shortcut::SaveFile);
        // Bind Tab and Shift+Tab inside the code surface so GPUI Component's
        // global FocusNext/FocusPrev never pulls focus out of the editor.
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
        let component_theme = Theme::global_mut(cx);
        component_theme.font_family = chrome::CHROME_FONT.into();
        // Root uses this as the rem base; the existing workbench uses 16px.
        component_theme.font_size = px(16.0);
        component_theme.mono_font_family = theme::mono();
        component_theme.mono_font_size = px(theme::T_MONO);
        component_theme.background = theme::canvas().into();
        component_theme.foreground = theme::bone().into();
        component_theme.border = theme::edge().into();
        component_theme.input = theme::edge().into();
        component_theme.caret = theme::focus().into();
        component_theme.ring = theme::focus().into();
        component_theme.selection = theme::selection().into();
        component_theme.muted = theme::panel().into();
        component_theme.muted_foreground = theme::ash().into();
        component_theme.popover = theme::panel_lift().into();
        component_theme.popover_foreground = theme::bone().into();
        // Menu highlights follow the workbench selection, not the library gray.
        component_theme.accent = theme::selection().into();
        component_theme.accent_foreground = theme::bone().into();
        component_theme.scrollbar = theme::canvas().into();
        component_theme.scrollbar_thumb = theme::edge().into();
        component_theme.scrollbar_thumb_hover = theme::ash().into();
        component_theme.radius = px(chrome::CONTROL_RADIUS);
        component_theme.shadow = false;
        let highlight = Arc::make_mut(&mut component_theme.highlight_theme);
        highlight.style.editor_background = Some(theme::canvas().into());
        highlight.style.editor_foreground = Some(theme::bone().into());
        highlight.style.editor_active_line = Some(theme::panel().into());
        highlight.style.editor_line_number = Some(theme::ash().into());
        highlight.style.editor_active_line_number = Some(theme::bone().into());
        // The diff view and editor both read these colors so code stays in step.
        highlight.style.syntax = theme::syntax::colors();
    }

    pub(crate) fn open(
        project: PathBuf,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut editor = Self::new(Source { project, path }, "", window, cx);
        editor.load(window, cx);
        editor
    }

    fn new(source: Source, text: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let language = editor_language(&source.path);
        let focus_handle = cx.focus_handle();
        let doc = EditorDoc::new(text, language);
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_global::<TerminalFont>(|_, cx| cx.notify()));
        subscriptions.push(cx.on_focus_in(&focus_handle, window, |editor, window, cx| {
            editor.reset_cursor_blink(window, cx);
            cx.notify();
        }));
        subscriptions.push(cx.on_focus_out(&focus_handle, window, |editor, _, _, cx| {
            editor._blink_task = None;
            editor.cursor_visible = true;
            editor.composition.clear();
            editor.composition_selection = 0..0;
            cx.notify();
        }));

        let mut editor = Self {
            source,
            language,
            focus_handle,
            doc,
            syntax: EditorSyntax::new(),
            layout: LayoutCache::default(),
            geometry: None,
            soft_wrap: false,
            scroll_x: 0.0,
            scroll_y: 0.0,
            cursor_visible: true,
            composition: String::new(),
            composition_selection: 0..0,
            selecting: None,
            v_scrollbar_drag: None,
            h_scrollbar_drag: None,
            hover_v_scrollbar: false,
            hover_h_scrollbar: false,
            search: SearchState::default(),
            find_input: None,
            replace_input: None,
            goto_open: false,
            goto_input: None,
            snapshot: None,
            loading: false,
            saving: false,
            saves_locked: false,
            error: None,
            error_during_load: false,
            prompt_pending: false,
            close_after_save: false,
            pending_position: None,
            generation: 0,
            syntax_generation: 0,
            syntax_trailing_edits: Vec::new(),
            _subscriptions: subscriptions,
            _load_task: None,
            _save_task: None,
            _syntax_task: None,
            _blink_task: None,
        };
        if !text.is_empty() {
            editor.schedule_syntax_parse(false, cx);
        }
        editor
    }

    pub(crate) fn title(&self) -> String {
        self.source
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "File".to_owned())
    }

    pub(crate) fn focus(&self, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.focus_handle);
    }

    fn is_read_only(&self) -> bool {
        self.loading || self.saves_locked || self.snapshot.is_none()
    }

    /// Move the caret to a 1-based `(line, column)` once the file buffer is ready.
    pub(crate) fn reveal_position(
        &mut self,
        line: u32,
        column: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = Position {
            line: line.saturating_sub(1),
            character: column.unwrap_or(1).saturating_sub(1),
        };
        if self.snapshot.is_some() && !self.loading {
            self.pending_position = None;
            self.doc.set_cursor_position(position);
            self.ensure_cursor_visible(true, cx);
            self.reset_cursor_blink(window, cx);
            cx.notify();
        } else {
            self.pending_position = Some(position);
        }
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.snapshot.is_some() && self.doc.is_dirty()
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.saving
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.loading || self.saving
    }

    pub(crate) fn lock_saves(&mut self, locked: bool, cx: &mut Context<Self>) {
        self.saves_locked = locked;
        cx.notify();
    }

    pub(crate) fn retarget(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let language = editor_language(&path);
        let language_changed = language != self.language;
        self.language = language;
        self.source.path = path.clone();
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.path = path;
        }
        if language_changed {
            self.syntax.clear();
            self.schedule_syntax_parse(false, cx);
        }
        cx.notify();
    }

    pub(crate) fn reload_clean(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty() {
            self.load(window, cx);
        }
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.saving {
            return;
        }
        let project = self.source.project.clone();
        let path = self.source.path.clone();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.error = None;
        self.error_during_load = true;
        let work = cx
            .background_executor()
            .spawn(async move { project_files::load_text_file(&project, &path) });
        let handle = window.window_handle();
        self._load_task = Some(cx.spawn(async move |editor, cx| {
            let result = work.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = editor.update(cx, |editor, cx| {
                    if editor.generation != generation {
                        return;
                    }
                    editor.loading = false;
                    match result {
                        Ok(snapshot) => {
                            editor.doc.reset(&snapshot.text, editor.language);
                            editor.syntax.clear();
                            editor.syntax_trailing_edits.clear();
                            editor.scroll_x = 0.0;
                            editor.scroll_y = 0.0;
                            editor.snapshot = Some(snapshot);
                            editor.error = None;
                            if let Some(position) = editor.pending_position.take() {
                                editor.doc.set_cursor_position(position);
                                editor.ensure_cursor_visible(true, cx);
                            }
                            editor.recompute_search_matches();
                            editor.schedule_syntax_parse(false, cx);
                            editor.reset_cursor_blink(window, cx);
                        }
                        Err(error) => editor.error = Some(error),
                    }
                    cx.emit(FileEditorEvent::Changed);
                    cx.notify();
                });
            });
        }));
        cx.emit(FileEditorEvent::Changed);
        cx.notify();
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saves_locked || self.loading || self.saving || !self.is_dirty() {
            return;
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let project = self.source.project.clone();
        let text = self.doc.buffer.to_string_lossy_joined();
        let saved_revision = self.doc.revision();
        self.saving = true;
        self.error = None;
        self.error_during_load = false;
        let generation = self.generation;
        let work = cx
            .background_executor()
            .spawn(async move { project_files::save_text_file(&project, &snapshot, &text) });
        let handle = window.window_handle();
        self._save_task = Some(cx.spawn(async move |editor, cx| {
            let result = work.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = editor.update(cx, |editor, cx| {
                    if editor.generation != generation {
                        return;
                    }
                    editor.complete_save(result, saved_revision, window, cx);
                });
            });
        }));
        cx.emit(FileEditorEvent::Changed);
        cx.notify();
    }

    fn complete_save(
        &mut self,
        result: Result<FileSnapshot, FileError>,
        saved_revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        match result {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.doc.mark_saved(saved_revision);
                self.error = None;
                cx.emit(FileEditorEvent::Saved);
                if self.close_after_save {
                    self.close_after_save = false;
                    if self.is_dirty() {
                        self.request_close(window, cx);
                    } else {
                        cx.emit(FileEditorEvent::CloseReady);
                    }
                }
            }
            Err(error) => {
                self.error = Some(error);
                self.close_after_save = false;
            }
        }
        cx.emit(FileEditorEvent::Changed);
        cx.notify();
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_pending {
            return;
        }
        if self.saving {
            self.close_after_save = true;
            return;
        }
        if !self.is_dirty() {
            cx.emit(FileEditorEvent::CloseReady);
            return;
        }
        self.prompt_pending = true;
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Save changes to {}?", self.title()),
            Some("Your unsaved edits will be lost if you discard them."),
            &["Cancel", "Save", "Discard"],
            cx,
        );
        let handle = window.window_handle();
        cx.spawn(async move |editor, cx| {
            let answer = answer.await.ok();
            let _ = handle.update(cx, |_, window, cx| {
                let _ = editor.update(cx, |editor, cx| {
                    editor.prompt_pending = false;
                    match answer {
                        Some(1) if editor.is_dirty() => {
                            editor.close_after_save = true;
                            editor.save(window, cx);
                        }
                        Some(1 | 2) => cx.emit(FileEditorEvent::CloseReady),
                        _ => editor.focus(window, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn request_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_pending || self.loading || self.saving {
            return;
        }
        if !self.is_dirty() {
            self.load(window, cx);
            return;
        }
        self.prompt_pending = true;
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "Reload this file from disk?",
            Some("Reloading discards your unsaved edits. Copy any changes you want to keep first."),
            &["Cancel", "Reload"],
            cx,
        );
        let handle = window.window_handle();
        cx.spawn(async move |editor, cx| {
            let reload = answer.await.ok() == Some(1);
            let _ = handle.update(cx, |_, window, cx| {
                let _ = editor.update(cx, |editor, cx| {
                    editor.prompt_pending = false;
                    if reload {
                        editor.load(window, cx);
                    } else {
                        editor.focus(window, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn schedule_syntax_parse(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let Some(language) = self.language else {
            self.syntax.clear();
            self._syntax_task = None;
            return;
        };
        self.syntax_generation = self.syntax_generation.wrapping_add(1);
        let syntax_gen = self.syntax_generation;
        let version = self.doc.buffer.version();
        let text = self.doc.buffer.to_string_lossy_joined();
        let delay = if debounce && text.len() >= SYNTAX_LARGE_THRESHOLD_BYTES {
            Some(SYNTAX_DEBOUNCE_LARGE)
        } else {
            None
        };
        let background = cx.background_executor().clone();
        self._syntax_task = Some(cx.spawn(async move |editor, cx| {
            if let Some(delay) = delay {
                background.timer(delay).await;
            }
            let parsed = background
                .spawn(async move { DocumentHighlights::parse(&text, language) })
                .await;
            let _ = editor.update(cx, |editor, cx| {
                if editor.syntax_generation != syntax_gen {
                    return;
                }
                let trailing: Vec<EditDelta> = editor
                    .syntax_trailing_edits
                    .iter()
                    .filter(|(edit_ver, _)| *edit_ver > version)
                    .map(|(_, delta)| *delta)
                    .collect();
                editor.syntax_trailing_edits.clear();
                editor.syntax.install(parsed, trailing);
                cx.notify();
            });
        }));
    }

    fn after_edit(&mut self, deltas: &[EditDelta], window: &mut Window, cx: &mut Context<Self>) {
        let changed = deltas.iter().any(|d| d.old_len > 0 || d.new_len > 0);
        if changed {
            let version = self.doc.buffer.version();
            for &delta in deltas {
                self.syntax.record_delta(delta);
                if self.syntax_trailing_edits.len() < 128 {
                    self.syntax_trailing_edits.push((version, delta));
                }
            }
            self.recompute_search_matches();
            self.schedule_syntax_parse(true, cx);
            cx.emit(FileEditorEvent::Changed);
        }
        self.ensure_cursor_visible(false, cx);
        self.reset_cursor_blink(window, cx);
        cx.notify();
    }

    fn reset_cursor_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        if !accessibility::motion_enabled() || !self.focus_handle.is_focused(window) {
            self._blink_task = None;
            return;
        }
        let executor = cx.background_executor().clone();
        self._blink_task = Some(cx.spawn(async move |editor, cx| {
            loop {
                executor.timer(CURSOR_BLINK_INTERVAL).await;
                let Ok(keep_going) = editor.update(cx, |editor, cx| {
                    if !accessibility::motion_enabled() {
                        editor.cursor_visible = true;
                        cx.notify();
                        return false;
                    }
                    editor.cursor_visible = !editor.cursor_visible;
                    cx.notify();
                    true
                }) else {
                    break;
                };
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn ensure_cursor_visible(&mut self, center: bool, cx: &mut Context<Self>) {
        let Some(geometry) = &self.geometry else {
            return;
        };
        let (line_idx, col_byte) = self.doc.buffer.byte_to_line_col(self.doc.selection.head);
        let tab_width = self.doc.indent.width.max(1);
        let row_idx = self
            .layout
            .row_for_line_col(self.soft_wrap, line_idx, col_byte);
        let lh = geometry.line_height.max(1.0);
        let viewport_h = f32::from(geometry.text_bounds.size.height) - TOP_PAD;
        let row_top = row_idx as f32 * lh;
        let row_bottom = row_top + lh;

        if center {
            let target = (row_top - viewport_h * 0.4).max(0.0);
            self.scroll_y = target.min(geometry.max_scroll_y);
        } else {
            let margin = lh.min(viewport_h * 0.25);
            if row_top < self.scroll_y + margin {
                self.scroll_y = (row_top - margin).max(0.0);
            } else if row_bottom > self.scroll_y + viewport_h - margin {
                self.scroll_y =
                    (row_bottom - viewport_h + margin).clamp(0.0, geometry.max_scroll_y);
            }
        }

        if !self.soft_wrap {
            let vis_col =
                buffer::visual_column(self.doc.buffer.line(line_idx), col_byte, tab_width);
            let caret_x = vis_col as f32 * geometry.char_width;
            let viewport_w = f32::from(geometry.text_bounds.size.width).max(1.0);
            let h_margin = (geometry.char_width * 4.0).min(viewport_w * 0.25);
            if caret_x < self.scroll_x + h_margin {
                self.scroll_x = (caret_x - h_margin).max(0.0);
            } else if caret_x > self.scroll_x + viewport_w - h_margin {
                self.scroll_x = (caret_x - viewport_w + h_margin).clamp(0.0, geometry.max_scroll_x);
            }
        } else {
            self.scroll_x = 0.0;
        }
        let _ = cx;
    }

    fn toggle_soft_wrap(&mut self, cx: &mut Context<Self>) {
        self.soft_wrap = !self.soft_wrap;
        if self.soft_wrap {
            self.scroll_x = 0.0;
        }
        self.ensure_cursor_visible(false, cx);
        cx.notify();
    }

    fn cycle_indent(&mut self, cx: &mut Context<Self>) {
        self.doc.indent = self.doc.indent.cycle();
        cx.notify();
    }

    // --- Find / Replace & Go to Line overlays ---

    fn ensure_find_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_none() {
            let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find…"));
            let sub = cx.subscribe_in(
                &find,
                window,
                |editor, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value().to_string();
                        editor.search.query = query;
                        editor.recompute_search_matches();
                        if let Some(active) = editor.search.active_match
                            && let Some(range) = editor.search.matches.get(active).cloned()
                        {
                            editor.jump_to_match(range, window, cx);
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary } => {
                        if *secondary {
                            editor.find_prev(window, cx);
                        } else {
                            editor.find_next(window, cx);
                        }
                    }
                    _ => {}
                },
            );
            self._subscriptions.push(sub);
            self.find_input = Some(find);
        }
        if self.replace_input.is_none() {
            let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace…"));
            let sub = cx.subscribe_in(
                &replace,
                window,
                |editor, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        editor.search.replace_text = input.read(cx).value().to_string();
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        editor.replace_current(window, cx);
                    }
                    _ => {}
                },
            );
            self._subscriptions.push(sub);
            self.replace_input = Some(replace);
        }
    }

    fn open_find(&mut self, with_replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_open = false;
        self.ensure_find_inputs(window, cx);
        self.search.open = true;
        self.search.replace_open = with_replace;

        let selected = self.doc.selected_text();
        if !selected.is_empty() && !selected.contains('\n') && selected.len() <= 200 {
            self.search.query = selected.clone();
            if let Some(find) = &self.find_input {
                find.update(cx, |input, cx| input.set_value(selected, window, cx));
            }
        }
        self.recompute_search_matches();
        if let Some(find) = &self.find_input {
            find.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.open = false;
        self.goto_open = true;
        if self.goto_input.is_none() {
            let goto = cx.new(|cx| InputState::new(window, cx).placeholder("Line or line:col…"));
            let sub = cx.subscribe_in(
                &goto,
                window,
                |editor, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        editor.submit_goto(window, cx);
                    }
                },
            );
            self._subscriptions.push(sub);
            self.goto_input = Some(goto);
        }
        if let Some(goto) = &self.goto_input {
            let pos = self.doc.cursor_position();
            let current = format!("{}", pos.line + 1);
            goto.update(cx, |input, cx| {
                input.set_value(current, window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn submit_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(goto) = &self.goto_input else {
            return;
        };
        let raw = goto.read(cx).value().trim().to_owned();
        if let Some((line, col)) = parse_goto_target(&raw) {
            self.goto_open = false;
            self.reveal_position(line, col, window, cx);
            self.focus(window, cx);
        }
        cx.notify();
    }

    fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_overlay = self.search.open || self.goto_open;
        self.search.open = false;
        self.search.matches.clear();
        self.search.active_match = None;
        self.goto_open = false;
        if had_overlay {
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
        if self.search.matches.is_empty() {
            self.search.active_match = None;
            return;
        }
        let cursor = self.doc.selection.start();
        let idx = self
            .search
            .matches
            .partition_point(|m| m.start < cursor)
            .min(self.search.matches.len() - 1);
        self.search.active_match = Some(idx);
    }

    fn jump_to_match(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.doc.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        self.doc.goal_column = None;
        self.ensure_cursor_visible(true, cx);
        self.reset_cursor_blink(window, cx);
    }

    fn find_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.matches.is_empty() {
            self.recompute_search_matches();
        }
        if self.search.matches.is_empty() {
            return;
        }
        let next = match self.search.active_match {
            Some(idx) => (idx + 1) % self.search.matches.len(),
            None => 0,
        };
        self.search.active_match = Some(next);
        let range = self.search.matches[next].clone();
        self.jump_to_match(range, window, cx);
        cx.notify();
    }

    fn find_prev(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.matches.is_empty() {
            self.recompute_search_matches();
        }
        if self.search.matches.is_empty() {
            return;
        }
        let prev = match self.search.active_match {
            Some(0) | None => self.search.matches.len() - 1,
            Some(idx) => idx - 1,
        };
        self.search.active_match = Some(prev);
        let range = self.search.matches[prev].clone();
        self.jump_to_match(range, window, cx);
        cx.notify();
    }

    fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() || self.search.matches.is_empty() {
            return;
        }
        let idx = self.search.active_match.unwrap_or(0);
        let Some(range) = self.search.matches.get(idx).cloned() else {
            return;
        };
        let replacement = self.search.replace_text.clone();
        self.doc.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        let delta = self.doc.insert_text(&replacement, true);
        self.after_edit(&[delta], window, cx);
        if !self.search.matches.is_empty() {
            let next_idx = self
                .search
                .active_match
                .unwrap_or(0)
                .min(self.search.matches.len() - 1);
            let next_range = self.search.matches[next_idx].clone();
            self.jump_to_match(next_range, window, cx);
        }
        cx.notify();
    }

    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() || self.search.matches.is_empty() {
            return;
        }
        let matches = self.search.matches.clone();
        let replacement = self.search.replace_text.clone();
        let deltas = self.doc.replace_all_matches(&matches, &replacement);
        self.after_edit(&deltas, window, cx);
    }

    // --- Clipboard helpers ---

    fn copy_selection(&self, cx: &mut Context<Self>) {
        let text = if self.doc.selection.is_empty() {
            let (line_idx, _) = self.doc.buffer.byte_to_line_col(self.doc.selection.head);
            format!("{}\n", self.doc.buffer.line(line_idx))
        } else {
            self.doc.selected_text()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        if self.doc.selection.is_empty() {
            let (line_idx, _) = self.doc.buffer.byte_to_line_col(self.doc.selection.head);
            cx.write_to_clipboard(ClipboardItem::new_string(format!(
                "{}\n",
                self.doc.buffer.line(line_idx)
            )));
            let delta = self.doc.delete_lines();
            self.after_edit(&[delta], window, cx);
        } else {
            self.copy_selection(cx);
            let delta = self.doc.backspace();
            self.after_edit(&[delta], window, cx);
        }
    }

    fn paste_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .or_else(|| match clipboard::paste_content(cx) {
                Some(PasteContent::Text(text)) => Some(text),
                _ => None,
            });
        let Some(text) = text else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let delta = self.doc.insert_text(&text, true);
        self.after_edit(&[delta], window, cx);
    }

    // --- Keyboard & Mouse handlers ---

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let ctrl_only = m.control && !m.alt && !m.platform;
        let alt_only = m.alt && !m.control && !m.platform;
        let no_cmd = !m.control && !m.alt && !m.platform;

        if ctrl_only && !m.shift {
            match key {
                "a" => {
                    self.doc.select_all();
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "c" => {
                    self.copy_selection(cx);
                    cx.stop_propagation();
                    return;
                }
                "x" => {
                    self.cut_selection(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    self.paste_clipboard(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "z" => {
                    if !self.is_read_only() {
                        let deltas = self.doc.undo();
                        self.after_edit(&deltas, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "y" => {
                    if !self.is_read_only() {
                        let deltas = self.doc.redo();
                        self.after_edit(&deltas, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "f" => {
                    self.open_find(false, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "h" => {
                    self.open_find(true, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "g" => {
                    self.open_goto(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "l" => {
                    self.doc.select_line();
                    self.ensure_cursor_visible(false, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "/" => {
                    if !self.is_read_only() {
                        let deltas = self.doc.toggle_comment(self.language);
                        self.after_edit(&deltas, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" => {
                    if !self.is_read_only() {
                        let delta = self.doc.delete_word_left();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "delete" => {
                    if !self.is_read_only() {
                        let delta = self.doc.delete_word_right();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        if ctrl_only && m.shift {
            match key {
                "z" => {
                    if !self.is_read_only() {
                        let deltas = self.doc.redo();
                        self.after_edit(&deltas, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "k" => {
                    if !self.is_read_only() {
                        let delta = self.doc.delete_lines();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "d" => {
                    if !self.is_read_only() {
                        let delta = self.doc.duplicate_selection_or_lines();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        if alt_only {
            match key {
                "z" if !m.shift => {
                    self.toggle_soft_wrap(cx);
                    cx.stop_propagation();
                    return;
                }
                "up" if !m.shift => {
                    if !self.is_read_only()
                        && let Some(delta) = self.doc.move_lines(false)
                    {
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "down" if !m.shift => {
                    if !self.is_read_only()
                        && let Some(delta) = self.doc.move_lines(true)
                    {
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "down" if m.shift => {
                    if !self.is_read_only() {
                        let delta = self.doc.duplicate_selection_or_lines();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // Navigation keys (with optional Shift to extend and Ctrl for word/document jumps).
        if !m.alt && !m.platform {
            match key {
                "left" => {
                    self.doc.move_left(m.shift, m.control);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "right" => {
                    self.doc.move_right(m.shift, m.control);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" if !m.control => {
                    self.doc.move_vertical(-1, m.shift);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" if !m.control => {
                    self.doc.move_vertical(1, m.shift);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "home" => {
                    self.doc.move_home(m.shift, m.control);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "end" => {
                    self.doc.move_end(m.shift, m.control);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "pageup" if !m.control => {
                    let step = self
                        .geometry
                        .as_ref()
                        .map_or(20, |g| g.visible_rows_count.saturating_sub(2).max(1))
                        as isize;
                    self.doc.move_vertical(-step, m.shift);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "pagedown" if !m.control => {
                    let step = self
                        .geometry
                        .as_ref()
                        .map_or(20, |g| g.visible_rows_count.saturating_sub(2).max(1))
                        as isize;
                    self.doc.move_vertical(step, m.shift);
                    self.ensure_cursor_visible(false, cx);
                    self.reset_cursor_blink(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "f3" if !m.control => {
                    if self.search.open {
                        if m.shift {
                            self.find_prev(window, cx);
                        } else {
                            self.find_next(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    return;
                }
                _ => {}
            }
        }

        if no_cmd {
            match key {
                "escape" => {
                    if self.search.open || self.goto_open {
                        self.close_overlays(window, cx);
                    } else if !self.doc.selection.is_empty() {
                        self.doc.collapse_selection();
                        self.reset_cursor_blink(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "enter" => {
                    if !self.is_read_only() {
                        let delta = self.doc.insert_newline_auto_indent();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" => {
                    if !self.is_read_only() {
                        let delta = self.doc.backspace();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "delete" => {
                    if !self.is_read_only() {
                        let delta = self.doc.delete_forward();
                        self.after_edit(&[delta], window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "tab" => {
                    if !self.is_read_only() {
                        let deltas = if m.shift {
                            self.doc.outdent_selection()
                        } else {
                            self.doc.indent_selection()
                        };
                        self.after_edit(&deltas, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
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
        window.focus(&self.focus_handle);
        let Some(geometry) = &self.geometry else {
            return;
        };

        // Check vertical scrollbar hit.
        if let Some(vbar) = geometry.v_scrollbar
            && vbar.track.contains(&event.position)
        {
            if vbar.thumb.contains(&event.position) {
                self.v_scrollbar_drag = Some(ScrollbarDrag {
                    pointer_offset: f32::from(event.position.y - vbar.thumb.top()),
                });
            } else {
                let thumb_h = f32::from(vbar.thumb.size.height);
                let travel = (f32::from(vbar.track.size.height) - thumb_h).max(1.0);
                let target_thumb_y = (f32::from(event.position.y - vbar.track.top())
                    - thumb_h * 0.5)
                    .clamp(0.0, travel);
                self.scroll_y = (target_thumb_y / travel) * vbar.max_scroll;
                self.v_scrollbar_drag = Some(ScrollbarDrag {
                    pointer_offset: thumb_h * 0.5,
                });
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // Check horizontal scrollbar hit.
        if let Some(hbar) = geometry.h_scrollbar
            && hbar.track.contains(&event.position)
        {
            if hbar.thumb.contains(&event.position) {
                self.h_scrollbar_drag = Some(ScrollbarDrag {
                    pointer_offset: f32::from(event.position.x - hbar.thumb.left()),
                });
            } else {
                let thumb_w = f32::from(hbar.thumb.size.width);
                let travel = (f32::from(hbar.track.size.width) - thumb_w).max(1.0);
                let target_thumb_x = (f32::from(event.position.x - hbar.track.left())
                    - thumb_w * 0.5)
                    .clamp(0.0, travel);
                self.scroll_x = (target_thumb_x / travel) * hbar.max_scroll;
                self.h_scrollbar_drag = Some(ScrollbarDrag {
                    pointer_offset: thumb_w * 0.5,
                });
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // Click in line-number gutter selects whole line(s).
        if geometry.is_in_gutter(event.position) {
            let line = geometry.line_at_y(
                event.position.y,
                &self.doc.buffer,
                self.scroll_y,
                self.soft_wrap,
                &self.layout,
            );
            let range = self.doc.buffer.line_full_range(line);
            if event.modifiers.shift {
                let anchor_line = self
                    .doc
                    .buffer
                    .byte_to_line_col(self.doc.selection.anchor)
                    .0;
                self.select_line_span(anchor_line, line);
                self.selecting = Some(DragMode::Line { anchor_line });
            } else {
                self.doc.selection = Selection {
                    anchor: range.start,
                    head: range.end,
                };
                self.doc.goal_column = None;
                self.selecting = Some(DragMode::Line { anchor_line: line });
            }
            self.reset_cursor_blink(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let byte = geometry.byte_at_point(
            event.position,
            &self.doc.buffer,
            self.scroll_x,
            self.scroll_y,
            self.soft_wrap,
            &self.layout,
        );
        match event.click_count {
            2 => {
                let range = self.doc.buffer.word_range_at(byte);
                self.doc.selection = Selection {
                    anchor: range.start,
                    head: range.end,
                };
                self.doc.goal_column = None;
                self.selecting = Some(DragMode::Word {
                    anchor_start: range.start,
                    anchor_end: range.end,
                });
            }
            3.. => {
                let line = self.doc.buffer.byte_to_line_col(byte).0;
                let range = self.doc.buffer.line_full_range(line);
                self.doc.selection = Selection {
                    anchor: range.start,
                    head: range.end,
                };
                self.doc.goal_column = None;
                self.selecting = Some(DragMode::Line { anchor_line: line });
            }
            _ => {
                self.doc.move_head_to(byte, event.modifiers.shift);
                self.doc.goal_column = None;
                self.selecting = Some(DragMode::Char);
            }
        }
        self.reset_cursor_blink(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(geometry) = &self.geometry else {
            return;
        };

        if let Some(drag) = self.v_scrollbar_drag {
            if let Some(vbar) = geometry.v_scrollbar {
                let thumb_h = f32::from(vbar.thumb.size.height);
                let travel = (f32::from(vbar.track.size.height) - thumb_h).max(1.0);
                let thumb_y = (f32::from(event.position.y - vbar.track.top())
                    - drag.pointer_offset)
                    .clamp(0.0, travel);
                self.scroll_y = (thumb_y / travel) * vbar.max_scroll;
                cx.notify();
            }
            return;
        }

        if let Some(drag) = self.h_scrollbar_drag {
            if let Some(hbar) = geometry.h_scrollbar {
                let thumb_w = f32::from(hbar.thumb.size.width);
                let travel = (f32::from(hbar.track.size.width) - thumb_w).max(1.0);
                let thumb_x = (f32::from(event.position.x - hbar.track.left())
                    - drag.pointer_offset)
                    .clamp(0.0, travel);
                self.scroll_x = (thumb_x / travel) * hbar.max_scroll;
                cx.notify();
            }
            return;
        }

        if let Some(mode) = self.selecting {
            // Auto-scroll when dragging past top/bottom edges.
            if event.position.y < geometry.bounds.top() {
                let overflow = f32::from(geometry.bounds.top() - event.position.y);
                self.scroll_y = (self.scroll_y - overflow.min(geometry.line_height * 2.0)).max(0.0);
            } else if event.position.y > geometry.bounds.bottom() {
                let overflow = f32::from(event.position.y - geometry.bounds.bottom());
                self.scroll_y = (self.scroll_y + overflow.min(geometry.line_height * 2.0))
                    .min(geometry.max_scroll_y);
            }

            let byte = geometry.byte_at_point(
                event.position,
                &self.doc.buffer,
                self.scroll_x,
                self.scroll_y,
                self.soft_wrap,
                &self.layout,
            );
            match mode {
                DragMode::Char => {
                    self.doc.selection.head = byte;
                }
                DragMode::Word {
                    anchor_start,
                    anchor_end,
                } => {
                    let range = self.doc.buffer.word_range_at(byte);
                    if byte < anchor_start {
                        self.doc.selection = Selection {
                            anchor: anchor_end,
                            head: range.start,
                        };
                    } else {
                        self.doc.selection = Selection {
                            anchor: anchor_start,
                            head: range.end.max(anchor_end),
                        };
                    }
                }
                DragMode::Line { anchor_line } => {
                    let current_line = geometry.line_at_y(
                        event.position.y,
                        &self.doc.buffer,
                        self.scroll_y,
                        self.soft_wrap,
                        &self.layout,
                    );
                    self.select_line_span(anchor_line, current_line);
                }
            }
            cx.notify();
            return;
        }

        let hover_v = geometry
            .v_scrollbar
            .is_some_and(|bar| bar.track.contains(&event.position));
        let hover_h = geometry
            .h_scrollbar
            .is_some_and(|bar| bar.track.contains(&event.position));
        if hover_v != self.hover_v_scrollbar || hover_h != self.hover_h_scrollbar {
            self.hover_v_scrollbar = hover_v;
            self.hover_h_scrollbar = hover_h;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting.take().is_some()
            || self.v_scrollbar_drag.take().is_some()
            || self.h_scrollbar_drag.take().is_some()
        {
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self
            .geometry
            .as_ref()
            .map_or(TerminalFont::global(cx).line_height_px(), |g| g.line_height);
        let delta = event.delta.pixel_delta(px(line_height * 3.0));
        let max_y = self.geometry.as_ref().map_or(0.0, |g| g.max_scroll_y);
        let max_x = self.geometry.as_ref().map_or(0.0, |g| g.max_scroll_x);

        if event.modifiers.shift && !self.soft_wrap {
            let dx = if delta.y != px(0.0) { delta.y } else { delta.x };
            self.scroll_x = (self.scroll_x - f32::from(dx)).clamp(0.0, max_x);
        } else {
            if delta.y != px(0.0) {
                self.scroll_y = (self.scroll_y - f32::from(delta.y)).clamp(0.0, max_y);
            }
            if delta.x != px(0.0) && !self.soft_wrap {
                self.scroll_x = (self.scroll_x - f32::from(delta.x)).clamp(0.0, max_x);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn select_line_span(&mut self, anchor_line: usize, current_line: usize) {
        if current_line >= anchor_line {
            let start = self.doc.buffer.line_full_range(anchor_line).start;
            let end = self.doc.buffer.line_full_range(current_line).end;
            self.doc.selection = Selection {
                anchor: start,
                head: end,
            };
        } else {
            let start = self.doc.buffer.line_full_range(current_line).start;
            let end = self.doc.buffer.line_full_range(anchor_line).end;
            self.doc.selection = Selection {
                anchor: end,
                head: start,
            };
        }
        self.doc.goal_column = None;
    }

    // --- Chrome rendering helpers ---

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let relative = self
            .source
            .path
            .strip_prefix(&self.source.project)
            .unwrap_or(&self.source.path);
        let parent = relative
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| format!("{}/", p.to_string_lossy().replace('\\', "/")));
        let filename = self.title();
        let dirty = self.is_dirty();
        let saving = self.saving;
        let can_save = dirty && !saving && !self.loading && !self.saves_locked;
        let soft_wrap = self.soft_wrap;
        let find_open = self.search.open;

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
                img(crate::assets::project_icon(&self.source.path, false, false))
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
                    .tooltip(text_tooltip(relative.display().to_string()))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .overflow_hidden()
                            .when_some(parent, |row, dir| {
                                row.child(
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
                                    .child(filename),
                            ),
                    )
                    .when(dirty || saving, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .text_color(if saving {
                                    theme::ash()
                                } else {
                                    theme::modified()
                                })
                                .child(if saving { "Saving…" } else { "Modified" }),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(header_icon_button(
                        "editor-find-btn",
                        "icons/search.svg",
                        "Find (Ctrl+F)",
                        find_open,
                        cx.listener(|editor, _, window, cx| {
                            if editor.search.open {
                                editor.close_overlays(window, cx);
                            } else {
                                editor.open_find(false, window, cx);
                            }
                        }),
                    ))
                    .child(header_text_button(
                        "editor-wrap-btn",
                        "Wrap",
                        "Toggle word wrap (Alt+Z)",
                        soft_wrap,
                        true,
                        cx.listener(|editor, _, _, cx| editor.toggle_soft_wrap(cx)),
                    ))
                    .child(header_icon_button(
                        "editor-reload-btn",
                        "icons/refresh.svg",
                        "Reload from disk",
                        false,
                        cx.listener(|editor, _, window, cx| editor.request_reload(window, cx)),
                    ))
                    .child(header_text_button(
                        "editor-save-btn",
                        if saving { "Saving…" } else { "Save" },
                        "Save file (Ctrl+S)",
                        can_save,
                        can_save,
                        cx.listener(|editor, _, window, cx| editor.save(window, cx)),
                    )),
            )
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.search.open {
            return None;
        }
        let find_input = self.find_input.as_ref()?;
        let replace_input = self.replace_input.as_ref()?;
        let replace_open = self.search.replace_open;
        let case_sensitive = self.search.case_sensitive;
        let whole_word = self.search.whole_word;
        let match_count = self.search.matches.len();
        let active_match = self.search.active_match;
        let status = if self.search.query.is_empty() {
            String::new()
        } else if match_count == 0 {
            "No results".to_owned()
        } else {
            format!("{} of {}", active_match.unwrap_or(0) + 1, match_count)
        };
        let has_matches = match_count > 0;
        let can_replace = has_matches && !self.is_read_only();

        Some(
            div()
                .id("editor-find-bar")
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .border_b_1()
                .border_color(theme::edge())
                .bg(theme::floor())
                .font_family(chrome::CHROME_FONT)
                .on_action(
                    cx.listener(|editor, _: &gpui_component::input::Escape, window, cx| {
                        editor.close_overlays(window, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(header_icon_button(
                            "find-toggle-replace",
                            if replace_open {
                                "icons/chevron-down.svg"
                            } else {
                                "icons/chevron-right.svg"
                            },
                            "Toggle replace (Ctrl+H)",
                            replace_open,
                            cx.listener(|editor, _, window, cx| {
                                editor.search.replace_open = !editor.search.replace_open;
                                if editor.search.replace_open
                                    && let Some(replace) = &editor.replace_input
                                {
                                    replace.update(cx, |input, cx| input.focus(window, cx));
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            div().w(px(260.0)).min_w(px(140.0)).flex_shrink().child(
                                Input::new(find_input)
                                    .h(px(26.0))
                                    .font_family(chrome::CHROME_FONT)
                                    .text_size(px(12.0)),
                            ),
                        )
                        .child(header_icon_button(
                            "find-case-toggle",
                            "icons/case-sensitive.svg",
                            "Match case",
                            case_sensitive,
                            cx.listener(|editor, _, window, cx| {
                                editor.search.case_sensitive = !editor.search.case_sensitive;
                                editor.recompute_search_matches();
                                if let Some(idx) = editor.search.active_match
                                    && let Some(range) = editor.search.matches.get(idx).cloned()
                                {
                                    editor.jump_to_match(range, window, cx);
                                }
                                cx.notify();
                            }),
                        ))
                        .child(header_text_button(
                            "find-word-toggle",
                            "ab",
                            "Match whole word",
                            whole_word,
                            true,
                            cx.listener(|editor, _, window, cx| {
                                editor.search.whole_word = !editor.search.whole_word;
                                editor.recompute_search_matches();
                                if let Some(idx) = editor.search.active_match
                                    && let Some(range) = editor.search.matches.get(idx).cloned()
                                {
                                    editor.jump_to_match(range, window, cx);
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            div()
                                .min_w(px(64.0))
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .text_color(if match_count == 0 && !self.search.query.is_empty() {
                                    theme::error()
                                } else {
                                    theme::ash()
                                })
                                .child(status),
                        )
                        .child(header_icon_button(
                            "find-prev-btn",
                            "icons/chevron-up.svg",
                            "Previous match (Shift+Enter)",
                            false,
                            cx.listener(|editor, _, window, cx| editor.find_prev(window, cx)),
                        ))
                        .child(header_icon_button(
                            "find-next-btn",
                            "icons/chevron-down.svg",
                            "Next match (Enter)",
                            false,
                            cx.listener(|editor, _, window, cx| editor.find_next(window, cx)),
                        ))
                        .child(div().flex_1())
                        .child(header_icon_button(
                            "find-close-btn",
                            "icons/close.svg",
                            "Close (Escape)",
                            false,
                            cx.listener(|editor, _, window, cx| editor.close_overlays(window, cx)),
                        )),
                )
                .when(replace_open, |bar| {
                    bar.child(
                        div()
                            .pl(px(30.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div().w(px(260.0)).min_w(px(140.0)).flex_shrink().child(
                                    Input::new(replace_input)
                                        .h(px(26.0))
                                        .font_family(chrome::CHROME_FONT)
                                        .text_size(px(12.0)),
                                ),
                            )
                            .child(header_text_button(
                                "replace-one-btn",
                                "Replace",
                                "Replace current match (Enter)",
                                false,
                                can_replace,
                                cx.listener(|editor, _, window, cx| {
                                    editor.replace_current(window, cx)
                                }),
                            ))
                            .child(header_text_button(
                                "replace-all-btn",
                                "Replace all",
                                "Replace all matches",
                                false,
                                can_replace,
                                cx.listener(|editor, _, window, cx| editor.replace_all(window, cx)),
                            )),
                    )
                }),
        )
    }

    fn render_goto_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.goto_open {
            return None;
        }
        let goto_input = self.goto_input.as_ref()?;
        let total = self.doc.buffer.line_count();
        Some(
            div()
                .id("editor-goto-bar")
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(6.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .border_b_1()
                .border_color(theme::edge())
                .bg(theme::floor())
                .font_family(chrome::CHROME_FONT)
                .on_action(
                    cx.listener(|editor, _: &gpui_component::input::Escape, window, cx| {
                        editor.close_overlays(window, cx);
                    }),
                )
                .child(
                    div()
                        .text_size(px(chrome::TITLEBAR_TEXT_SIZE))
                        .text_color(theme::ash())
                        .child("Go to line:"),
                )
                .child(
                    div().w(px(160.0)).child(
                        Input::new(goto_input)
                            .h(px(26.0))
                            .font_family(chrome::CHROME_FONT)
                            .text_size(px(12.0)),
                    ),
                )
                .child(
                    div()
                        .text_size(px(chrome::DETAIL_TEXT_SIZE))
                        .text_color(theme::ash())
                        .child(format!("1–{total} (or line:col)")),
                )
                .child(header_text_button(
                    "goto-submit-btn",
                    "Jump",
                    "Go to line (Enter)",
                    false,
                    true,
                    cx.listener(|editor, _, window, cx| editor.submit_goto(window, cx)),
                ))
                .child(div().flex_1())
                .child(header_icon_button(
                    "goto-close-btn",
                    "icons/close.svg",
                    "Close (Escape)",
                    false,
                    cx.listener(|editor, _, window, cx| editor.close_overlays(window, cx)),
                )),
        )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pos = self.doc.cursor_position();
        let line_count = self.doc.buffer.line_count();
        let cursor_label = if self.doc.selection.is_empty() {
            format!("Ln {}, Col {}", pos.line + 1, pos.character + 1)
        } else {
            let selected_chars = self.doc.selected_text().chars().count();
            let (first_line, last_line) = self.doc.selected_line_bounds();
            let selected_lines = last_line - first_line + 1;
            if selected_lines > 1 {
                format!(
                    "Ln {}, Col {} ({selected_lines} lines, {selected_chars} selected)",
                    pos.line + 1,
                    pos.character + 1
                )
            } else {
                format!(
                    "Ln {}, Col {} ({selected_chars} selected)",
                    pos.line + 1,
                    pos.character + 1
                )
            }
        };
        let indent_label = self.doc.indent.label();
        let line_ending = self
            .snapshot
            .as_ref()
            .map_or("LF", |s| match s.line_ending {
                LineEnding::Lf => "LF",
                LineEnding::CrLf => "CRLF",
            });
        let encoding = if self.snapshot.as_ref().is_some_and(|s| s.bom) {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let wrap_label = if self.soft_wrap {
            "Wrap: On"
        } else {
            "Wrap: Off"
        };
        let language_label = syntax::language_display_name(self.language);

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
            .child(
                div()
                    .id("status-cursor-pos")
                    .group("status-cursor-pos")
                    .cursor_pointer()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .hover(|el| el.bg(theme::panel_hover()))
                    .tooltip(text_tooltip("Go to line (Ctrl+G)"))
                    .on_click(cx.listener(|editor, _, window, cx| editor.open_goto(window, cx)))
                    .child(hover_label("status-cursor-pos", cursor_label)),
            )
            .child(div().child(format!(
                "{line_count} {}",
                if line_count == 1 { "line" } else { "lines" }
            )))
            .child(div().flex_1())
            .child(
                div()
                    .id("status-indent")
                    .group("status-indent")
                    .cursor_pointer()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .hover(|el| el.bg(theme::panel_hover()))
                    .tooltip(text_tooltip(
                        "Cycle indentation (Spaces: 2 / Spaces: 4 / Tabs: 4)",
                    ))
                    .on_click(cx.listener(|editor, _, _, cx| editor.cycle_indent(cx)))
                    .child(hover_label("status-indent", indent_label)),
            )
            .child(div().child(line_ending))
            .child(div().child(encoding))
            .child(
                div()
                    .id("status-wrap")
                    .group("status-wrap")
                    .cursor_pointer()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .hover(|el| el.bg(theme::panel_hover()))
                    .tooltip(text_tooltip("Toggle word wrap (Alt+Z)"))
                    .on_click(cx.listener(|editor, _, _, cx| editor.toggle_soft_wrap(cx)))
                    .child(hover_label("status-wrap", wrap_label)),
            )
            .child(div().text_color(theme::bone()).child(language_label))
    }
}

fn parse_goto_target(raw: &str) -> Option<(u32, Option<u32>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((line_part, col_part)) = trimmed.split_once(':') {
        let line: u32 = line_part.trim().parse().ok()?;
        let col: u32 = col_part.trim().parse().ok()?;
        Some((line.max(1), Some(col.max(1))))
    } else {
        let line: u32 = trimmed.parse().ok()?;
        Some((line.max(1), None))
    }
}

fn header_icon_button(
    id: &'static str,
    icon_path: &'static str,
    tip: &'static str,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .tab_index(0)
        .cursor_pointer()
        .size(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(chrome::CONTROL_RADIUS))
        .when(active, |el| el.bg(theme::panel_hover()))
        .hover(|el| el.bg(theme::panel_hover()))
        .focus_visible(|el| el.bg(theme::panel_hover()))
        .tooltip(text_tooltip(tip))
        .on_click(on_click)
        .child(svg().path(icon_path).size(px(14.0)).text_color(if active {
            theme::bone()
        } else {
            theme::ash()
        }))
}

fn header_text_button(
    id: &'static str,
    label: &'static str,
    tip: &'static str,
    active: bool,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .group(id)
        .tab_index(0)
        .h(px(24.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(if active {
            theme::edge_hard()
        } else {
            theme::edge_soft()
        })
        .when(active, |el| el.bg(theme::panel_hover()))
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if !enabled {
            theme::ash()
        } else if active {
            theme::bone()
        } else {
            theme::ash()
        })
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|el| el.bg(theme::panel_hover()))
                .focus_visible(|el| el.bg(theme::panel_hover()).text_color(theme::focus()))
                .on_click(on_click)
        })
        .tooltip(text_tooltip(tip))
        .map(|el| {
            if enabled {
                el.child(hover_label(id, label))
            } else {
                el.child(label)
            }
        })
}

fn utf16_byte_range(text: &str, range: Range<usize>) -> Range<usize> {
    let mut start = text.len();
    let mut end = text.len();
    let mut units = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if units >= range.start && start == text.len() {
            start = byte_idx;
        }
        if units >= range.end {
            end = byte_idx;
            break;
        }
        units += ch.len_utf16();
    }
    if range.start >= units {
        start = text.len();
    }
    if range.end >= units {
        end = text.len();
    }
    start.min(end)..end
}

impl EntityInputHandler for FileEditor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let start = self.doc.buffer.utf16_to_byte(range_utf16.start);
        let end = self
            .doc
            .buffer
            .utf16_to_byte(range_utf16.end.max(range_utf16.start));
        *actual_range =
            Some(self.doc.buffer.byte_to_utf16(start)..self.doc.buffer.byte_to_utf16(end));
        Some(self.doc.buffer.slice_to_string(start..end))
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled_input && self.is_read_only() {
            return None;
        }
        let start = self.doc.buffer.byte_to_utf16(self.doc.selection.start());
        let end = self.doc.buffer.byte_to_utf16(self.doc.selection.end());
        Some(UTF16Selection {
            range: start..end,
            reversed: self.doc.selection.reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if self.composition.is_empty() {
            return None;
        }
        let base = self.doc.buffer.byte_to_utf16(self.doc.selection.start());
        Some(base..base + self.composition.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composition.clear();
        self.composition_selection = 0..0;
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
        self.composition.clear();
        self.composition_selection = 0..0;
        let delta = if let Some(range_utf16) = range_utf16 {
            let start = self.doc.buffer.utf16_to_byte(range_utf16.start);
            let end = self
                .doc
                .buffer
                .utf16_to_byte(range_utf16.end.max(range_utf16.start));
            let normalized_len = if text.contains("\r\n") {
                text.replace("\r\n", "\n").len()
            } else {
                text.len()
            };
            self.doc
                .replace_range_for_ime(start..end, text, start + normalized_len)
        } else {
            self.doc.insert_text(text, false)
        };
        self.after_edit(&[delta], window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        let bytes = range_utf16
            .map(|r| {
                let base = self.doc.buffer.byte_to_utf16(self.doc.selection.start());
                let rel_start = r.start.saturating_sub(base);
                let rel_end = r.end.saturating_sub(base);
                utf16_byte_range(&self.composition, rel_start..rel_end)
            })
            .unwrap_or(0..self.composition.len());
        self.composition.replace_range(bytes, new_text);
        let len = self.composition.encode_utf16().count();
        self.composition_selection = new_selected_range_utf16
            .map(|r| r.start.min(len)..r.end.min(len))
            .unwrap_or(len..len);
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
        let geometry = self.geometry.as_ref()?;
        let byte = geometry.byte_at_point(
            point,
            &self.doc.buffer,
            self.scroll_x,
            self.scroll_y,
            self.soft_wrap,
            &self.layout,
        );
        let byte = self.doc.buffer.clamp_byte(byte);
        Some(self.doc.buffer.byte_to_utf16(byte))
    }
}

impl EventEmitter<FileEditorEvent> for FileEditor {}

impl Render for FileEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.snapshot.is_some();
        let find_bar = self.render_find_bar(cx);
        let goto_bar = self.render_goto_bar(cx);

        div()
            .id("file-editor")
            .key_context("FileEditor")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme::canvas())
            .on_action(cx.listener(|editor, _: &SaveFile, window, cx| editor.save(window, cx)))
            .child(self.render_header(cx))
            .when_some(find_bar, |view, bar| view.child(bar))
            .when_some(goto_bar, |view, bar| view.child(bar))
            .when(ready, |view| {
                view.child(
                    div()
                        .id("file-editor-surface")
                        .key_context(SURFACE_CONTEXT)
                        .track_focus(&self.focus_handle)
                        .tab_index(0)
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .cursor(if self.hover_v_scrollbar || self.hover_h_scrollbar {
                            CursorStyle::Arrow
                        } else {
                            CursorStyle::IBeam
                        })
                        .on_action(cx.listener(|editor, _: &Indent, window, cx| {
                            if !editor.is_read_only() {
                                let deltas = editor.doc.indent_selection();
                                editor.after_edit(&deltas, window, cx);
                            }
                        }))
                        .on_action(cx.listener(|editor, _: &Outdent, window, cx| {
                            if !editor.is_read_only() {
                                let deltas = editor.doc.outdent_selection();
                                editor.after_edit(&deltas, window, cx);
                            }
                        }))
                        .on_key_down(cx.listener(Self::on_key_down))
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                        .on_scroll_wheel(cx.listener(Self::on_scroll))
                        .child(EditorElement {
                            editor: cx.entity(),
                        }),
                )
            })
            .when(!ready, |view| {
                view.child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .items_center()
                        .p(px(chrome::CONTENT_INSET))
                        .font_family(chrome::CHROME_FONT)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(chrome::CONTROL_TEXT_SIZE))
                        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                        .text_color(theme::ash())
                        .child(if self.loading {
                            "Opening file…"
                        } else {
                            "This file could not be opened."
                        }),
                )
            })
            .when_some(self.error.as_ref(), |view, error| {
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
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(chrome::CONTROL_TEXT_SIZE))
                        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                        .text_color(theme::error())
                        .child(div().flex_1().min_w_0().child(error.to_string()))
                        .child(
                            div()
                                .id("recover-file")
                                .tab_index(0)
                                .cursor_pointer()
                                .flex_shrink_0()
                                .h(px(chrome::CONTROL_HEIGHT))
                                .px(px(chrome::INSET))
                                .flex()
                                .items_center()
                                .rounded(px(chrome::CONTROL_RADIUS))
                                .border_1()
                                .border_color(theme::edge_soft())
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(chrome::CONTROL_TEXT_SIZE))
                                .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                                .text_color(theme::bone())
                                .hover(|button| button.bg(theme::panel_hover()))
                                .focus_visible(|button| {
                                    button.bg(theme::panel_hover()).text_color(theme::focus())
                                })
                                .on_click(cx.listener(move |editor, _, window, cx| {
                                    if conflict
                                        || (editor.error_during_load && editor.snapshot.is_some())
                                    {
                                        editor.request_reload(window, cx);
                                    } else if editor.snapshot.is_some() {
                                        editor.save(window, cx);
                                    } else {
                                        editor.load(window, cx);
                                    }
                                }))
                                .child(if conflict {
                                    "Reload from disk"
                                } else {
                                    "Retry"
                                }),
                        ),
                )
            })
            .when(ready, |view| view.child(self.render_status_bar(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::project_files::LineEnding;
    use gpui::TestAppContext;
    use gpui_component::Root;

    fn snapshot(text: &str) -> FileSnapshot {
        FileSnapshot {
            path: PathBuf::from("synthetic-project/file.txt"),
            text: text.to_owned(),
            baseline: text.as_bytes().to_vec(),
            line_ending: LineEnding::Lf,
            bom: false,
        }
    }

    #[gpui::test]
    fn large_editor_replacements_deletions_and_undo(cx: &mut TestAppContext) {
        cx.update(FileEditor::initialize);
        let original = "Unicode 😀 line of source text\n".repeat(4000);
        let (root, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = FileEditor::new(
                    Source {
                        project: PathBuf::from("synthetic-project"),
                        path: PathBuf::from("synthetic-project/file.json"),
                    },
                    &original,
                    window,
                    cx,
                );
                editor.snapshot = Some(snapshot(&original));
                editor.focus(window, cx);
                editor
            });
            Root::new(editor, window, cx)
        });
        let editor = root.read_with(cx, |root, _| {
            root.view().clone().downcast::<FileEditor>().ok().unwrap()
        });
        for replacement in ["replacement 😀\n".repeat(6000), "x".repeat(100_000)] {
            cx.simulate_keystrokes("ctrl-a");
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(replacement.clone()))
            });
            cx.simulate_keystrokes("ctrl-v");
            cx.run_until_parked();
            assert!(editor.read_with(cx, |editor, _| editor.is_dirty()));
            assert_eq!(
                editor.read_with(cx, |editor, _| editor.doc.buffer.to_string_lossy_joined()),
                replacement
            );
            cx.simulate_keystrokes("ctrl-a backspace");
            cx.run_until_parked();
            assert!(editor.read_with(cx, |editor, _| editor.doc.buffer.is_empty()));
            for _ in 0..2 {
                cx.simulate_keystrokes("ctrl-z");
                cx.run_until_parked();
                if !editor.read_with(cx, |editor, _| editor.is_dirty()) {
                    break;
                }
            }
            assert!(!editor.read_with(cx, |editor, _| editor.is_dirty()));
            assert_eq!(
                editor.read_with(cx, |editor, _| editor.doc.buffer.to_string_lossy_joined()),
                original
            );
        }
    }

    #[gpui::test]
    fn editor_tracks_unicode_edits_undo_and_late_save_completion(cx: &mut TestAppContext) {
        cx.update(FileEditor::initialize);
        let (root, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = FileEditor::new(
                    Source {
                        project: PathBuf::from("synthetic-project"),
                        path: PathBuf::from("synthetic-project/file.txt"),
                    },
                    "original",
                    window,
                    cx,
                );
                editor.snapshot = Some(snapshot("original"));
                editor.focus(window, cx);
                editor
            });
            Root::new(editor, window, cx)
        });
        let editor = root.read_with(cx, |root, _| {
            root.view().clone().downcast::<FileEditor>().ok().unwrap()
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("😀 edited");
        assert!(editor.read_with(cx, |editor, _| editor.is_dirty()));
        cx.simulate_keystrokes("ctrl-z");
        assert!(!editor.read_with(cx, |editor, _| editor.is_dirty()));

        let mut events = cx.events(&editor);
        cx.update(|window, app| {
            editor.update(app, |editor, cx| {
                editor.doc.select_all();
                let d1 = editor.doc.insert_text("first edit", true);
                editor.after_edit(&[d1], window, cx);
                let saved_rev = editor.doc.revision();
                editor.doc.select_all();
                let d2 = editor.doc.insert_text("newer edit", true);
                editor.after_edit(&[d2], window, cx);
                editor.complete_save(Ok(snapshot("first edit")), saved_rev, window, cx);
                assert!(editor.is_dirty());
                assert_eq!(editor.doc.buffer.to_string_lossy_joined(), "newer edit");
                assert_eq!(editor.snapshot.as_ref().unwrap().text, "first edit");
            });
        });
        let mut saved_events = 0;
        while let Ok(event) = events.try_recv() {
            if event == FileEditorEvent::Saved {
                saved_events += 1;
            }
        }
        assert_eq!(saved_events, 1);

        cx.update(|window, app| {
            editor.update(app, |editor, cx| {
                editor.close_after_save = true;
                editor.complete_save(Err(FileError::Conflict), editor.doc.revision(), window, cx);
                assert!(editor.is_dirty());
                assert!(!editor.close_after_save);
                assert_eq!(editor.error, Some(FileError::Conflict));
            });
        });
        assert_eq!(events.try_recv().unwrap(), FileEditorEvent::Changed);
        assert!(events.try_recv().is_err());

        cx.update(|window, app| {
            editor.update(app, |editor, cx| {
                editor.close_after_save = true;
                let rev = editor.doc.revision();
                editor.complete_save(Ok(snapshot("newer edit")), rev, window, cx);
                assert!(!editor.is_dirty());
            });
        });
        assert_eq!(events.try_recv().unwrap(), FileEditorEvent::Saved);
        assert_eq!(events.try_recv().unwrap(), FileEditorEvent::CloseReady);
        assert_eq!(events.try_recv().unwrap(), FileEditorEvent::Changed);
        assert!(events.try_recv().is_err());
    }

    #[gpui::test]
    fn reveal_position_moves_cursor_to_one_based_line_and_column(cx: &mut TestAppContext) {
        cx.update(FileEditor::initialize);
        let text = "first line\nsecond line\nthird line here\n";
        let (root, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = FileEditor::new(
                    Source {
                        project: PathBuf::from("synthetic-project"),
                        path: PathBuf::from("synthetic-project/file.rs"),
                    },
                    text,
                    window,
                    cx,
                );
                editor.snapshot = Some(snapshot(text));
                editor
            });
            Root::new(editor, window, cx)
        });
        let editor = root.read_with(cx, |root, _| {
            root.view().clone().downcast::<FileEditor>().ok().unwrap()
        });
        cx.update(|window, app| {
            editor.update(app, |editor, cx| {
                editor.reveal_position(3, Some(7), window, cx);
                assert_eq!(
                    editor.doc.cursor_position(),
                    Position {
                        line: 2,
                        character: 6,
                    }
                );
            });
        });
    }

    #[gpui::test]
    fn shortcuts_indent_outdent_comment_find_replace_and_wrap(cx: &mut TestAppContext) {
        cx.update(FileEditor::initialize);
        let text = "fn demo() {\n    let alpha = 1;\n    let alpha_two = alpha;\n}";
        let (root, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = FileEditor::new(
                    Source {
                        project: PathBuf::from("synthetic-project"),
                        path: PathBuf::from("synthetic-project/demo.rs"),
                    },
                    text,
                    window,
                    cx,
                );
                editor.snapshot = Some(snapshot(text));
                editor.focus(window, cx);
                editor
            });
            Root::new(editor, window, cx)
        });
        let editor = root.read_with(cx, |root, _| {
            root.view().clone().downcast::<FileEditor>().ok().unwrap()
        });

        // Toggle word wrap with Alt+Z.
        assert!(!editor.read_with(cx, |e, _| e.soft_wrap));
        cx.simulate_keystrokes("alt-z");
        assert!(editor.read_with(cx, |e, _| e.soft_wrap));
        cx.simulate_keystrokes("alt-z");
        assert!(!editor.read_with(cx, |e, _| e.soft_wrap));

        // Tab & Shift+Tab indent/outdent cleanly even with Shift+Tab unbound globally.
        cx.simulate_keystrokes("down tab");
        assert_eq!(
            editor.read_with(cx, |e, _| e.doc.buffer.line(1).to_owned()),
            "        let alpha = 1;"
        );
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(
            editor.read_with(cx, |e, _| e.doc.buffer.line(1).to_owned()),
            "    let alpha = 1;"
        );

        // Ctrl+/ toggles line comment on Rust lines.
        cx.simulate_keystrokes("ctrl-/");
        assert_eq!(
            editor.read_with(cx, |e, _| e.doc.buffer.line(1).to_owned()),
            "    // let alpha = 1;"
        );
        cx.simulate_keystrokes("ctrl-/");
        assert_eq!(
            editor.read_with(cx, |e, _| e.doc.buffer.line(1).to_owned()),
            "    let alpha = 1;"
        );

        // Find + whole-word replace all + undo.
        cx.update(|window, app| {
            editor.update(app, |editor, cx| {
                editor.open_find(true, window, cx);
                editor.search.query = "alpha".to_owned();
                editor.search.whole_word = true;
                editor.search.replace_text = "beta".to_owned();
                editor.recompute_search_matches();
                assert_eq!(editor.search.matches.len(), 2);
                editor.replace_all(window, cx);
                assert_eq!(
                    editor.doc.buffer.to_string_lossy_joined(),
                    "fn demo() {\n    let beta = 1;\n    let alpha_two = beta;\n}"
                );
                editor.close_overlays(window, cx);
            });
        });
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(
            editor.read_with(cx, |e, _| e.doc.buffer.to_string_lossy_joined()),
            text
        );
    }
}
