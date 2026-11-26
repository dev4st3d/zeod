use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    Bounds, Context, EntityInputHandler, KeyDownEvent, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollWheelEvent,
    UTF16Selection, Window, px,
};

use super::{
    ClipboardNotice, HoveredLink, TerminalSession, TerminalSessionEvent, TerminalStatus,
    terminal_key_bytes,
};
use crate::services::clipboard::{self, PasteContent};
use crate::services::keymap::{Keymap, Shortcut};
use crate::services::terminal_engine::{
    MouseAction, MouseButton as TerminalMouseButton, MouseModifiers, SelectionKind,
};
use crate::services::terminal_font::TerminalFont;
use crate::services::terminal_links::{self, LinkTarget, ResolvedLink};

impl TerminalSession {
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        match Keymap::global(cx).terminal_shortcut(&event.keystroke) {
            Some(Shortcut::TerminalSelectAll) => {
                self.engine.select_all();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            Some(Shortcut::TerminalCopy) => {
                if !self.copy_selection(cx) {
                    let notice = if self.engine.modes().mouse_tracking {
                        ClipboardNotice::SelectWithShift
                    } else {
                        ClipboardNotice::NothingSelected
                    };
                    self.show_clipboard_notice(notice, cx);
                }
                cx.stop_propagation();
                return;
            }
            Some(Shortcut::TerminalPaste) => {
                if !self.paste_clipboard(cx) {
                    self.show_clipboard_notice(ClipboardNotice::NothingToPaste, cx);
                }
                cx.stop_propagation();
                return;
            }
            _ => {}
        }
        // Windows Terminal convention: Ctrl+C copies an active selection and
        // otherwise interrupts. Ctrl+V types clipboard text or copied files;
        // with neither (say, an image) it reaches the program, which may read
        // the clipboard itself.
        let plain_control =
            modifiers.control && !modifiers.alt && !modifiers.shift && !modifiers.platform;
        if plain_control
            && match event.keystroke.key.as_str() {
                "c" => self.copy_selection(cx),
                "v" => self.paste_clipboard(cx),
                _ => false,
            }
        {
            cx.stop_propagation();
            return;
        }
        if modifiers.shift
            && !modifiers.control
            && matches!(event.keystroke.key.as_str(), "pageup" | "pagedown")
        {
            let rows = i32::from(self.size.rows);
            self.engine.scroll(if event.keystroke.key == "pageup" {
                rows
            } else {
                -rows
            });
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Tab and Shift+Tab belong to the running program. Claude Code cycles
        // permission mode on Shift+Tab, and a reported key_char must not let
        // that chord bubble into workspace focus movement.
        if event.keystroke.key == "tab"
            && !modifiers.alt
            && !modifiers.control
            && !modifiers.platform
        {
            if let Some(bytes) =
                terminal_key_bytes(&event.keystroke, self.engine.modes().app_cursor)
            {
                self.send_input(bytes, cx);
            }
            cx.stop_propagation();
            return;
        }
        // Native text input owns printable text and IME composition. Handling
        // key_char here as well would duplicate committed platform input.
        if !modifiers.platform
            && !modifiers.alt
            && !modifiers.control
            && (event.keystroke.key_char.is_some() || event.keystroke.key == "space")
        {
            return;
        }
        // Windows reports AltGr text with Control and Alt held.
        if modifiers.alt && modifiers.control && event.keystroke.key_char.is_some() {
            return;
        }
        let Some(bytes) = terminal_key_bytes(&event.keystroke, self.engine.modes().app_cursor)
        else {
            return;
        };
        self.send_input(bytes, cx);
        cx.stop_propagation();
    }

    /// Types clipboard text, or copied files as paths. Returns false when the
    /// clipboard holds neither, such as an image a program may read itself.
    fn paste_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        let text = match clipboard::paste_content(cx) {
            Some(PasteContent::Text(text)) => text,
            Some(PasteContent::Files(paths)) => paste_paths(&paths),
            None => return false,
        };
        self.send_input(paste_bytes(&text, self.engine.modes().bracketed_paste), cx);
        true
    }

    pub(super) fn ensure_focus_tracking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self._focus_subscriptions.is_some() {
            return;
        }
        let handle = self.focus_handle.clone();
        let focused = cx.on_focus(&handle, window, |session, _, cx| {
            session.is_focused = true;
            if session.needs_attention {
                session.needs_attention = false;
                cx.emit(TerminalSessionEvent::AttentionChanged);
            }
            if session.engine.modes().focus_reporting {
                session.write_pty(b"\x1b[I".to_vec(), cx);
            }
            session.start_cursor_blink(cx);
            cx.notify();
        });
        let blurred = cx.on_blur(&handle, window, |session, _, cx| {
            session.is_focused = false;
            session.ctrl_held = false;
            session.clear_hovered_link();
            if session.engine.modes().focus_reporting {
                session.write_pty(b"\x1b[O".to_vec(), cx);
            }
            session.selecting = false;
            session.pressed_button = None;
            session._cursor_task.take();
            session.cursor_visible = true;
            cx.notify();
        });
        self._focus_subscriptions = Some((focused, blurred));
        if handle.is_focused(window) {
            self.is_focused = true;
            if self.needs_attention {
                self.needs_attention = false;
                cx.emit(TerminalSessionEvent::AttentionChanged);
            }
            self.start_cursor_blink(cx);
        }
    }

    pub(super) fn start_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        self._cursor_task.take();
        if !crate::services::accessibility::motion_enabled() {
            return;
        }
        self._cursor_task = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(600))
                    .await;
                let alive = view
                    .update(cx, |view, cx| {
                        if !crate::services::accessibility::motion_enabled() {
                            view.cursor_visible = true;
                            cx.notify();
                            return false;
                        }
                        if view.cursor_blinking {
                            view.cursor_visible = !view.cursor_visible;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        }));
    }

    fn mouse_cell(&self, point: Point<Pixels>) -> Option<(usize, usize, bool)> {
        self.geometry
            .as_ref()
            .map(|geometry| geometry.cell_at(point, self.size))
    }

    pub(super) fn clear_hovered_link(&mut self) -> bool {
        self.link_probe_generation = self.link_probe_generation.wrapping_add(1);
        self._link_probe_task = None;
        self.hovered_link.take().is_some()
    }

    pub(super) fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ctrl = event.modifiers.control && !event.modifiers.alt && !event.modifiers.platform;
        if self.ctrl_held != ctrl {
            self.ctrl_held = ctrl;
            self.update_link_hover(cx);
        }
    }

    pub(super) fn update_link_hover(&mut self, cx: &mut Context<Self>) {
        if !self.ctrl_held || self.selecting {
            if self.clear_hovered_link() {
                cx.notify();
            }
            return;
        }
        let Some(pointer) = self.last_pointer else {
            if self.clear_hovered_link() {
                cx.notify();
            }
            return;
        };
        let Some(geometry) = self.geometry else {
            return;
        };
        if !geometry.bounds.contains(&pointer) {
            if self.clear_hovered_link() {
                cx.notify();
            }
            return;
        }
        let (row, col, _) = geometry.cell_at(pointer, self.size);
        if self
            .hovered_link
            .as_ref()
            .is_some_and(|link| link.row == row && link.cols.contains(&col))
        {
            return;
        }
        let Some(cells) = self.engine.row_cells(row) else {
            if self.clear_hovered_link() {
                cx.notify();
            }
            return;
        };
        let Some(detected) = terminal_links::link_at(row, &cells, col) else {
            if self.clear_hovered_link() {
                cx.notify();
            }
            return;
        };
        match detected.target {
            LinkTarget::Url(url) => {
                self.link_probe_generation = self.link_probe_generation.wrapping_add(1);
                self._link_probe_task = None;
                self.hovered_link = Some(HoveredLink {
                    row: detected.row,
                    cols: detected.cols,
                    resolved: ResolvedLink::Url(url),
                });
                cx.notify();
            }
            LinkTarget::File(candidate) => {
                let changed = self.clear_hovered_link();
                let generation = self.link_probe_generation;
                let workspace = self.workspace.clone();
                let cols = detected.cols;
                let probe = cx.background_executor().spawn(async move {
                    terminal_links::resolve_project_file(&workspace, &candidate).map(|path| {
                        ResolvedLink::File {
                            path,
                            line: candidate.line,
                            column: candidate.column,
                        }
                    })
                });
                self._link_probe_task = Some(cx.spawn(async move |view, cx| {
                    let resolved = probe.await;
                    let _ = view.update(cx, |view, cx| {
                        if view.link_probe_generation != generation || !view.ctrl_held {
                            return;
                        }
                        view.hovered_link = resolved.map(|resolved| HoveredLink {
                            row,
                            cols,
                            resolved,
                        });
                        cx.notify();
                    });
                }));
                if changed {
                    cx.notify();
                }
            }
        }
    }

    fn activate_resolved_link(
        &self,
        resolved: ResolvedLink,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match resolved {
            ResolvedLink::Url(url) => cx.open_url(&url),
            ResolvedLink::File { path, line, column } => {
                cx.emit(TerminalSessionEvent::OpenFile {
                    path,
                    line,
                    column,
                    window: window.window_handle(),
                });
            }
        }
    }

    pub(super) fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        if self.needs_attention {
            self.needs_attention = false;
            cx.emit(TerminalSessionEvent::AttentionChanged);
            cx.notify();
        }
        let Some((row, col, right_half)) = self.mouse_cell(event.position) else {
            return;
        };
        if event.button == MouseButton::Left
            && event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.platform
        {
            if let Some(link) = self
                .hovered_link
                .as_ref()
                .filter(|link| link.row == row && link.cols.contains(&col))
                .cloned()
            {
                self.activate_resolved_link(link.resolved, window, cx);
                cx.stop_propagation();
                return;
            }
            if let Some(cells) = self.engine.row_cells(row)
                && let Some(detected) = terminal_links::link_at(row, &cells, col)
            {
                match detected.target {
                    LinkTarget::Url(url) => {
                        self.activate_resolved_link(ResolvedLink::Url(url), window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    LinkTarget::File(candidate) => {
                        let workspace = self.workspace.clone();
                        let handle = window.window_handle();
                        let probe = cx.background_executor().spawn(async move {
                            terminal_links::resolve_project_file(&workspace, &candidate).map(
                                |path| ResolvedLink::File {
                                    path,
                                    line: candidate.line,
                                    column: candidate.column,
                                },
                            )
                        });
                        cx.spawn(async move |view, cx| {
                            if let Some(ResolvedLink::File { path, line, column }) = probe.await {
                                let _ = view.update(cx, |_, cx| {
                                    cx.emit(TerminalSessionEvent::OpenFile {
                                        path,
                                        line,
                                        column,
                                        window: handle,
                                    });
                                });
                            }
                        })
                        .detach();
                        cx.stop_propagation();
                        return;
                    }
                }
            }
        }
        let button = terminal_mouse_button(event.button);
        if self.engine.modes().mouse_tracking && !event.modifiers.shift {
            self.pressed_button = Some(button);
            self.last_mouse_cell = Some((row, col));
            if let Some(bytes) = self.engine.mouse_report(
                button,
                MouseAction::Press,
                row,
                col,
                mouse_modifiers(event.modifiers),
            ) {
                self.write_pty(bytes, cx);
            }
        } else if event.button == MouseButton::Left {
            self.selecting = true;
            let kind = match event.click_count {
                2 => SelectionKind::Semantic,
                3.. => SelectionKind::Lines,
                _ if event.modifiers.alt => SelectionKind::Block,
                _ => SelectionKind::Simple,
            };
            self.engine.select_start(kind, row, col, right_half);
            cx.notify();
        }
        cx.stop_propagation();
    }

    pub(super) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_pointer = Some(event.position);
        self.ctrl_held =
            event.modifiers.control && !event.modifiers.alt && !event.modifiers.platform;
        let Some((row, col, right_half)) = self.mouse_cell(event.position) else {
            return;
        };
        if self.selecting {
            if let Some(geometry) = &self.geometry {
                if event.position.y < geometry.bounds.top() {
                    self.engine.scroll(1);
                } else if event.position.y > geometry.bounds.bottom() {
                    self.engine.scroll(-1);
                }
            }
            self.engine.select_update(row, col, right_half);
            cx.notify();
        } else {
            self.update_link_hover(cx);
            if !event.modifiers.shift && self.last_mouse_cell != Some((row, col)) {
                let button = self.pressed_button.unwrap_or(TerminalMouseButton::None);
                if let Some(bytes) = self.engine.mouse_report(
                    button,
                    MouseAction::Motion,
                    row,
                    col,
                    mouse_modifiers(event.modifiers),
                ) {
                    self.write_pty(bytes, cx);
                }
            }
        }
        self.last_mouse_cell = Some((row, col));
    }

    pub(super) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(button) = self.pressed_button.take()
            && let Some((row, col, _)) = self.mouse_cell(event.position)
            && let Some(bytes) = self.engine.mouse_report(
                button,
                MouseAction::Release,
                row,
                col,
                mouse_modifiers(event.modifiers),
            )
        {
            self.write_pty(bytes, cx);
        }
        self.selecting = false;
    }

    pub(super) fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row_height = TerminalFont::global(cx).line_height_px();
        let delta = event.delta.pixel_delta(px(row_height)).y;
        if delta == px(0.0) {
            return;
        }
        let lines = (f32::from(delta) / row_height)
            .abs()
            .ceil()
            .clamp(1.0, 20.0) as i32;
        let upward = delta > px(0.0);
        let modes = self.engine.modes();
        if !event.modifiers.shift && modes.mouse_tracking {
            let Some((row, col, _)) = self.mouse_cell(event.position) else {
                return;
            };
            let button = if upward {
                TerminalMouseButton::WheelUp
            } else {
                TerminalMouseButton::WheelDown
            };
            for _ in 0..lines {
                if let Some(bytes) = self.engine.mouse_report(
                    button,
                    MouseAction::Press,
                    row,
                    col,
                    mouse_modifiers(event.modifiers),
                ) {
                    self.write_pty(bytes, cx);
                }
            }
        } else if !event.modifiers.shift && modes.alternate_screen && modes.alternate_scroll {
            let key = if upward { b"\x1bOA" } else { b"\x1bOB" };
            self.write_pty(key.repeat(lines as usize), cx);
        } else {
            self.engine.scroll(if upward { lines } else { -lines });
        }
        cx.stop_propagation();
        cx.notify();
    }
}

fn terminal_mouse_button(button: MouseButton) -> TerminalMouseButton {
    match button {
        MouseButton::Left => TerminalMouseButton::Left,
        MouseButton::Middle => TerminalMouseButton::Middle,
        MouseButton::Right => TerminalMouseButton::Right,
        MouseButton::Navigate(_) => TerminalMouseButton::None,
    }
}

fn mouse_modifiers(modifiers: Modifiers) -> MouseModifiers {
    MouseModifiers {
        shift: modifiers.shift,
        alt: modifiers.alt,
        control: modifiers.control,
    }
}

/// Pasted text is typed for the program, as in Windows Terminal. Every line
/// break becomes Enter (`\r`), so Windows CRLF never doubles lines in remote
/// shells or editors. Other control characters are dropped, so a paste cannot
/// press keys such as Ctrl+C or close the bracketed-paste delimiters early.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut typed = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                characters.next_if_eq(&'\n');
                typed.push('\r');
            }
            '\n' => typed.push('\r'),
            '\t' => typed.push('\t'),
            character if character.is_control() => {}
            character => typed.push(character),
        }
    }
    if typed.is_empty() {
        return Vec::new();
    }
    if bracketed {
        format!("\x1b[200~{typed}\x1b[201~").into_bytes()
    } else {
        typed.into_bytes()
    }
}

/// Files copied in File Explorer paste as paths, quoted when they contain
/// spaces, like a file dropped on Windows Terminal.
fn paste_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| {
            let path = path.to_string_lossy();
            if path.contains(char::is_whitespace) {
                format!("\"{path}\"")
            } else {
                path.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// The terminal program owns its input buffer. Only uncommitted platform IME
// text lives here; committing writes UTF-8 once and clears this composition.
impl EntityInputHandler for TerminalSession {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = utf16_byte_range(&self.composition, range);
        *actual_range = Some(
            self.composition[..bytes.start].encode_utf16().count()
                ..self.composition[..bytes.end].encode_utf16().count(),
        );
        Some(self.composition[bytes].to_owned())
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled_input && !matches!(self.status, TerminalStatus::Running) {
            return None;
        }
        Some(UTF16Selection {
            range: self.composition_selection.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.composition.is_empty()).then(|| 0..self.composition.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composition.clear();
        self.composition_selection = 0..0;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition.clear();
        self.composition_selection = 0..0;
        self.send_input(text.as_bytes().to_vec(), cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.status, TerminalStatus::Running) {
            return;
        }
        let bytes = range
            .map(|range| utf16_byte_range(&self.composition, range))
            .unwrap_or(0..self.composition.len());
        self.composition.replace_range(bytes, text);
        let len = self.composition.encode_utf16().count();
        self.composition_selection = selected
            .map(|range| range.start.min(len)..range.end.min(len))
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
        self.geometry
            .as_ref()
            .map(|geometry| geometry.cursor_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.composition_selection.end)
    }
}

fn utf16_byte_range(text: &str, range: Range<usize>) -> Range<usize> {
    let mut utf16 = 0;
    let mut start = text.len();
    let mut end = text.len();
    for (byte, character) in text.char_indices() {
        let next = utf16 + character.len_utf16();
        if utf16 <= range.start && range.start < next {
            start = byte;
        }
        if utf16 < range.end && range.end <= next {
            end = byte + character.len_utf8();
        }
        utf16 = next;
    }
    if range.is_empty() {
        end = start;
    }
    start..end.max(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::terminal::TerminalEvent;
    use gpui::{point, size};

    #[gpui::test]
    fn native_selection_bypasses_mouse_capture_and_copies_only_selected_text(
        cx: &mut gpui::TestAppContext,
    ) {
        let (session, cx) = cx.add_window_view(|_, cx| {
            TerminalSession::new(
                std::path::PathBuf::from("synthetic-project"),
                super::super::TerminalSize::new(8, 80),
                cx,
            )
        });
        cx.update(|window, app| {
            session.update(app, |session, cx| {
                session.engine.feed(b"hello world\x1b[?1003h\x1b[?1006h");
                let bounds = Bounds::new(point(px(12.0), px(12.0)), size(px(640.0), px(144.0)));
                session.geometry = Some(super::super::TerminalGeometry {
                    bounds,
                    cell_width: px(8.0),
                    cell_height: px(18.0),
                    cursor_bounds: Bounds::new(bounds.origin, size(px(8.0), px(18.0))),
                });
                session.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(13.0), px(13.0)),
                        modifiers: Modifiers {
                            shift: true,
                            ..Default::default()
                        },
                        click_count: 2,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                assert!(session.selecting);
                assert_eq!(session.engine.selected_text().as_deref(), Some("hello"));
                session.copy_selection(cx);
                assert_eq!(
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .as_deref(),
                    Some("hello")
                );
                session.on_mouse_up(&MouseUpEvent::default(), window, cx);
                assert!(!session.selecting);
            });
        });
    }

    #[gpui::test]
    fn copy_never_replaces_the_clipboard_with_the_screen_and_program_copies_land(
        cx: &mut gpui::TestAppContext,
    ) {
        let (session, cx) = cx.add_window_view(|_, cx| {
            TerminalSession::new(
                std::path::PathBuf::from("synthetic-project"),
                super::super::TerminalSize::new(8, 80),
                cx,
            )
        });
        let key = |source: &str| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(source).unwrap(),
            is_held: false,
        };
        let clipboard = |cx: &mut Context<TerminalSession>| {
            cx.read_from_clipboard().and_then(|item| item.text())
        };
        cx.update(|window, app| {
            session.update(app, |session, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("copied by Claude".into()));
                // A fullscreen program captures the mouse and has drawn its own selection.
                session.apply_events(
                    vec![TerminalEvent::Output(
                        b"visible screen\x1b[?1002h\x1b[?1006h".to_vec(),
                    )],
                    cx,
                );
                session.on_key_down(&key("ctrl-shift-c"), window, cx);
                assert_eq!(clipboard(cx).as_deref(), Some("copied by Claude"));
                assert_eq!(
                    session.clipboard_notice,
                    Some(ClipboardNotice::SelectWithShift)
                );

                // Ctrl+C copies the terminal's own selection, then clears it so
                // the next Ctrl+C reaches the program as an interrupt.
                session
                    .engine
                    .select_start(SelectionKind::Semantic, 0, 0, false);
                session.on_key_down(&key("ctrl-c"), window, cx);
                assert_eq!(clipboard(cx).as_deref(), Some("visible"));
                assert_eq!(session.clipboard_notice, Some(ClipboardNotice::Copied));
                assert_eq!(session.engine.selected_text(), None);
                assert!(!session.copy_selection(cx));

                // Text a program copies with OSC 52 reaches the clipboard visibly.
                session.apply_events(
                    vec![TerminalEvent::Output(b"\x1b]52;c;cmVtb3Rl\x07".to_vec())],
                    cx,
                );
                assert_eq!(clipboard(cx).as_deref(), Some("remote"));
                assert_eq!(
                    session.clipboard_notice,
                    Some(ClipboardNotice::CopiedByProgram)
                );
            });
        });
    }

    #[gpui::test]
    fn native_ime_composition_is_local_until_committed(cx: &mut gpui::TestAppContext) {
        let (session, cx) = cx.add_window_view(|_, cx| {
            TerminalSession::new(
                std::path::PathBuf::from("synthetic-project"),
                super::super::TerminalSize::new(8, 80),
                cx,
            )
        });
        cx.update(|window, app| {
            session.update(app, |session, cx| {
                session.status = TerminalStatus::Running;
                session.replace_and_mark_text_in_range(None, "A😀B", Some(1..3), window, cx);
                assert_eq!(session.composition, "A😀B");
                assert_eq!(session.composition_selection, 1..3);
                assert_eq!(session.marked_text_range(window, cx), Some(0..4));
                assert_eq!(session.status, TerminalStatus::Running);
                session.unmark_text(window, cx);
                assert!(session.composition.is_empty());
            });
        });
    }

    #[test]
    fn paste_types_each_line_break_once_and_blocks_nested_delimiters() {
        assert_eq!(
            paste_bytes("first\nsecond", true),
            b"\x1b[200~first\rsecond\x1b[201~"
        );
        assert_eq!(
            paste_bytes("one\r\n\r\ntwo\rthree\n", true),
            b"\x1b[200~one\r\rtwo\rthree\r\x1b[201~"
        );
        assert_eq!(paste_bytes("first\r\nsecond", false), b"first\rsecond");
        assert_eq!(paste_bytes("\x1b[201~", true), b"\x1b[200~[201~\x1b[201~");
    }

    #[test]
    fn paste_drops_control_characters_but_keeps_tabs_and_unicode() {
        assert_eq!(
            paste_bytes("a\x03b\tc\x7f\u{9b}d é😀", false),
            "ab\tcd é😀".as_bytes()
        );
        assert!(paste_bytes("\x1b\x03", true).is_empty());
        assert!(paste_bytes("", false).is_empty());
    }

    #[test]
    fn copied_files_paste_as_paths_quoted_only_when_needed() {
        assert_eq!(
            paste_paths(&[
                PathBuf::from(r"C:\shots\diagram.png"),
                PathBuf::from(r"C:\My Files\notes.txt"),
            ]),
            r#"C:\shots\diagram.png "C:\My Files\notes.txt""#
        );
        assert_eq!(paste_paths(&[]), "");
    }

    #[test]
    fn ime_ranges_never_split_unicode_scalars() {
        assert_eq!(utf16_byte_range("A😀B", 1..3), 1..5);
        assert_eq!(utf16_byte_range("A😀B", 2..3), 1..5);
        assert_eq!(utf16_byte_range("A😀B", 4..4), 6..6);
        assert_eq!(utf16_byte_range("", 0..0), 0..0);
    }
}
