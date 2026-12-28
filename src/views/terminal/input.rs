use std::{
    ops::Range,
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, Bounds, Context, EntityInputHandler, KeyDownEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ScrollWheelEvent, UTF16Selection, Window, px,
};

use super::{
    ClipboardNotice, HoveredLink, TerminalSession, TerminalSessionEvent, TerminalStatus,
    terminal_key_bytes_for_keymap,
};
use crate::services::{
    clipboard::{self, PasteContent},
    keymap::{Keymap, Shortcut},
    terminal_engine::{
        MouseAction, MouseButton as TerminalMouseButton, MouseModifiers, SelectionKind,
    },
    terminal_font::TerminalFont,
    terminal_links::{self, FileCandidate, LinkTarget, ResolvedLink},
};

#[inline]
fn is_ctrl_only(m: Modifiers) -> bool {
    m.control && !m.alt && !m.platform
}

enum ProbeTarget {
    Hover(usize, Range<usize>, u64),
    Open(AnyWindowHandle),
}

impl TerminalSession {
    pub(super) fn on_key_down(
        &mut self,
        ev: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (m, key) = (ev.keystroke.modifiers, ev.keystroke.key.as_str());
        if let Some(sc) = Keymap::global(cx).terminal_shortcut(&ev.keystroke) {
            match sc {
                Shortcut::TerminalSelectAll => {
                    self.engine.select_all();
                    cx.notify();
                }
                Shortcut::TerminalCopy if !self.copy_selection(cx) => {
                    let n = if self.engine.modes().mouse_tracking {
                        ClipboardNotice::SelectWithShift
                    } else {
                        ClipboardNotice::NothingSelected
                    };
                    self.show_clipboard_notice(n, cx);
                }
                Shortcut::TerminalPaste if !self.paste_clipboard(cx) => {
                    self.show_clipboard_notice(ClipboardNotice::NothingToPaste, cx);
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        // Windows Terminal convention: Ctrl+C copies selection else interrupts;
        // Ctrl+V pastes text/files else reaches the program (e.g. image paste).
        if is_ctrl_only(m)
            && !m.shift
            && ((key == "c" && self.copy_selection(cx)) || (key == "v" && self.paste_clipboard(cx)))
        {
            cx.stop_propagation();
            return;
        }
        if m.shift && !m.control && matches!(key, "pageup" | "pagedown") {
            let rows = i32::from(self.size.rows);
            self.engine
                .scroll(if key == "pageup" { rows } else { -rows });
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let plain_tab = key == "tab" && !m.alt && !m.control && !m.platform;
        // Native text input owns printable text, AltGr text, and IME composition.
        let has_char = ev.keystroke.key_char.is_some();
        let text_owned = (!m.platform && !m.alt && !m.control && (has_char || key == "space"))
            || (m.alt && m.control && has_char);
        if !plain_tab && text_owned {
            return;
        }
        if let Some(bytes) = terminal_key_bytes_for_keymap(
            &ev.keystroke,
            self.engine.modes().app_cursor,
            Keymap::global(cx),
        ) {
            self.send_input(bytes, cx);
            cx.stop_propagation();
        } else if plain_tab {
            cx.stop_propagation();
        }
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        let text = match clipboard::paste_content(cx) {
            Some(PasteContent::Text(t)) => t,
            Some(PasteContent::Files(p)) => paste_paths(&p),
            None => return false,
        };
        self.send_input(paste_bytes(&text, self.engine.modes().bracketed_paste), cx);
        true
    }

    fn should_blink(&self) -> bool {
        self.rt.is_focused
            && self.rt.cursor_blinking
            && crate::services::accessibility::motion_enabled()
    }

    pub(super) fn ensure_focus_tracking(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.rt.focus_subs.is_some() {
            return;
        }
        let handle = self.focus_handle.clone();
        let focused = cx.on_focus(&handle, w, |s, _, cx| {
            s.rt.is_focused = true;
            s.clear_attention(cx);
            if s.engine.modes().focus_reporting {
                s.write_pty(b"\x1b[I".to_vec(), cx);
            }
            s.start_cursor_blink(cx);
            cx.notify();
        });
        let blurred = cx.on_blur(&handle, w, |s, _, cx| {
            s.rt.is_focused = false;
            s.rt.ctrl_held = false;
            s.clear_hovered_link();
            s.engine.clear_selection();
            if s.engine.modes().focus_reporting {
                s.write_pty(b"\x1b[O".to_vec(), cx);
            }
            s.rt.selecting = false;
            s.rt.last_select_pos = None;
            s.rt.pressed_button = None;
            s.rt.cursor_task = None;
            s.cursor_visible = true;
            cx.notify();
        });
        self.rt.focus_subs = Some((focused, blurred));
        if handle.is_focused(w) {
            self.rt.is_focused = true;
            self.clear_attention(cx);
            self.start_cursor_blink(cx);
        }
    }

    pub(super) fn sync_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        if !self.should_blink() {
            self.rt.cursor_task = None;
            return;
        }
        if self.rt.cursor_task.is_some() {
            return;
        }
        self.rt.cursor_task = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                let alive = view
                    .update(cx, |v, cx| {
                        if !v.should_blink() {
                            v.cursor_visible = true;
                            v.rt.cursor_task = None;
                            cx.notify();
                            return false;
                        }
                        if v.last_input_at.elapsed() >= Duration::from_millis(550) {
                            v.cursor_visible = !v.cursor_visible;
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

    pub(super) fn start_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.last_input_at = Instant::now();
        self.cursor_visible = true;
        self.sync_cursor_blink(cx);
    }

    fn mouse_cell(&self, point: Point<Pixels>) -> Option<(usize, usize, bool)> {
        self.rt.geometry.map(|g| g.cell_at(point, self.size))
    }

    fn report_mouse(
        &mut self,
        btn: TerminalMouseButton,
        act: MouseAction,
        (r, c): (usize, usize),
        m: Modifiers,
        n: usize,
        cx: &mut Context<Self>,
    ) {
        let mods = MouseModifiers {
            shift: m.shift,
            alt: m.alt,
            control: m.control,
        };
        if let Some(seq) = self.engine.mouse_report(btn, act, r, c, mods) {
            self.write_pty(if n == 1 { seq } else { seq.repeat(n) }, cx);
        }
    }

    fn cancel_link_probe(&mut self) {
        self.rt.link_probe_gen = self.rt.link_probe_gen.wrapping_add(1);
        self.rt.link_probe_task = None;
    }

    pub(super) fn clear_hovered_link(&mut self) -> bool {
        self.cancel_link_probe();
        self.rt.last_hover_cell = None;
        self.rt.hovered_link.take().is_some()
    }

    pub(super) fn on_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ctrl = is_ctrl_only(ev.modifiers);
        if self.rt.ctrl_held != ctrl {
            self.rt.ctrl_held = ctrl;
            self.rt.last_hover_cell = None;
            self.update_link_hover(cx);
        }
    }

    /// Resolve a file link candidate on a background worker, reusing `canonical_workspace`.
    fn probe_file_link(
        &mut self,
        cand: FileCandidate,
        target: ProbeTarget,
        cx: &mut Context<Self>,
    ) {
        let (ws, canonical) = (self.workspace.clone(), self.rt.canonical_workspace.clone());
        let probe = cx.background_executor().spawn(async move {
            let root = canonical.or_else(|| std::fs::canonicalize(&ws).ok());
            let resolved = root.as_deref().and_then(|r| {
                terminal_links::resolve_project_file_in_root(r, &cand).map(|path| {
                    ResolvedLink::File {
                        path,
                        line: cand.line,
                        column: cand.column,
                    }
                })
            });
            (root, resolved)
        });
        let is_hover = matches!(target, ProbeTarget::Hover(..));
        let cleared = is_hover && self.rt.hovered_link.take().is_some();
        let task = cx.spawn(async move |view, cx| {
            let (root, resolved) = probe.await;
            let _ = view.update(cx, |v, cx| {
                if v.rt.canonical_workspace.is_none() {
                    v.rt.canonical_workspace = root;
                }
                match target {
                    ProbeTarget::Hover(row, cols, gen_id) => {
                        if v.rt.link_probe_gen != gen_id || !v.rt.ctrl_held {
                            return;
                        }
                        v.rt.hovered_link = resolved.map(|res| HoveredLink(row, cols, res));
                        cx.notify();
                    }
                    ProbeTarget::Open(win) => {
                        if let Some(ResolvedLink::File { path, line, column }) = resolved {
                            cx.emit(TerminalSessionEvent::OpenFile(path, line, column, win));
                        }
                    }
                }
            });
        });
        if is_hover {
            self.rt.link_probe_task = Some(task);
            if cleared {
                cx.notify();
            }
        } else {
            task.detach();
        }
    }

    pub(super) fn update_link_hover(&mut self, cx: &mut Context<Self>) {
        let active = self.rt.ctrl_held && !self.rt.selecting;
        let ptr = self.rt.last_pointer.filter(|_| active);
        let Some((geo, ptr)) = self
            .rt
            .geometry
            .zip(ptr)
            .filter(|(g, p)| g.bounds.contains(p))
        else {
            if (self.rt.geometry.is_some() || !active || self.rt.last_pointer.is_none())
                && self.clear_hovered_link()
            {
                cx.notify();
            }
            return;
        };
        let (row, col, _) = geo.cell_at(ptr, self.size);
        if self.rt.last_hover_cell == Some((row, col)) {
            return;
        }
        self.rt.last_hover_cell = Some((row, col));
        if self
            .rt
            .hovered_link
            .as_ref()
            .is_some_and(|l| l.0 == row && l.1.contains(&col))
        {
            return;
        }
        let Some(det) = terminal_links::link_at(&self.engine, row, col) else {
            if self.rt.hovered_link.take().is_some() {
                self.cancel_link_probe();
                cx.notify();
            }
            return;
        };
        self.cancel_link_probe();
        match det.target {
            LinkTarget::Url(url) => {
                self.rt.hovered_link = Some(HoveredLink(det.row, det.cols, ResolvedLink::Url(url)));
                cx.notify();
            }
            LinkTarget::File(cand) => {
                let gen_id = self.rt.link_probe_gen;
                self.probe_file_link(cand, ProbeTarget::Hover(row, det.cols, gen_id), cx);
            }
        }
    }

    fn activate_link(&self, resolved: ResolvedLink, w: &Window, cx: &mut Context<Self>) {
        match resolved {
            ResolvedLink::Url(url) => cx.open_url(&url),
            ResolvedLink::File { path, line, column } => {
                cx.emit(TerminalSessionEvent::OpenFile(
                    path,
                    line,
                    column,
                    w.window_handle(),
                ));
            }
        }
    }

    pub(super) fn on_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        w.focus(&self.focus_handle);
        let mut notify = self.clear_attention(cx);
        let Some((row, col, right_half)) = self.mouse_cell(ev.position) else {
            if notify {
                cx.notify();
            }
            return;
        };
        if ev.button == MouseButton::Left && is_ctrl_only(ev.modifiers) {
            let hovered = self
                .rt
                .hovered_link
                .as_ref()
                .filter(|l| l.0 == row && l.1.contains(&col))
                .cloned();
            let opened = if let Some(HoveredLink(_, _, res)) = hovered {
                self.activate_link(res, w, cx);
                true
            } else if let Some(det) = terminal_links::link_at(&self.engine, row, col) {
                match det.target {
                    LinkTarget::Url(url) => self.activate_link(ResolvedLink::Url(url), w, cx),
                    LinkTarget::File(c) => {
                        self.probe_file_link(c, ProbeTarget::Open(w.window_handle()), cx);
                    }
                }
                true
            } else {
                false
            };
            if opened {
                if notify {
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
        }
        let btn = match ev.button {
            MouseButton::Left => TerminalMouseButton::Left,
            MouseButton::Middle => TerminalMouseButton::Middle,
            MouseButton::Right => TerminalMouseButton::Right,
            MouseButton::Navigate(_) => TerminalMouseButton::None,
        };
        if self.engine.modes().mouse_tracking && !ev.modifiers.shift {
            if self.engine.clear_selection() {
                notify = true;
            }
            self.rt.pressed_button = Some(btn);
            self.rt.last_mouse_cell = Some((row, col));
            self.report_mouse(btn, MouseAction::Press, (row, col), ev.modifiers, 1, cx);
        } else if ev.button == MouseButton::Left {
            self.rt.selecting = true;
            self.rt.last_select_pos = Some((row, col, right_half));
            let kind = match ev.click_count {
                2 => SelectionKind::Semantic,
                3.. => SelectionKind::Lines,
                _ if ev.modifiers.alt => SelectionKind::Block,
                _ => SelectionKind::Simple,
            };
            self.engine.select_start(kind, row, col, right_half);
            notify = true;
        }
        if notify {
            cx.notify();
        }
        cx.stop_propagation();
    }

    pub(super) fn on_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rt.last_pointer = Some(ev.position);
        let ctrl = is_ctrl_only(ev.modifiers);
        if self.rt.ctrl_held != ctrl {
            self.rt.ctrl_held = ctrl;
            self.rt.last_hover_cell = None;
        }
        if self.rt.selecting && ev.pressed_button != Some(MouseButton::Left) {
            self.rt.selecting = false;
            self.rt.last_select_pos = None;
        }
        let Some((row, col, right_half)) = self.mouse_cell(ev.position) else {
            return;
        };
        if ev.pressed_button.is_none()
            && let Some(btn) = self.rt.pressed_button.take()
        {
            self.report_mouse(btn, MouseAction::Release, (row, col), ev.modifiers, 1, cx);
        }
        if self.rt.selecting {
            let dir = self.rt.geometry.map_or(0, |g| {
                i32::from(ev.position.y < g.bounds.top())
                    - i32::from(ev.position.y > g.bounds.bottom())
            });
            if dir != 0 {
                self.engine.scroll(dir);
            }
            if dir != 0 || self.rt.last_select_pos != Some((row, col, right_half)) {
                self.rt.last_select_pos = Some((row, col, right_half));
                self.engine.select_update(row, col, right_half);
                cx.notify();
            }
        } else {
            self.update_link_hover(cx);
            let inside = self
                .rt
                .geometry
                .is_some_and(|g| g.bounds.contains(&ev.position));
            if !ev.modifiers.shift
                && (inside || self.rt.pressed_button.is_some())
                && self.rt.last_mouse_cell != Some((row, col))
            {
                let btn = self.rt.pressed_button.unwrap_or(TerminalMouseButton::None);
                self.report_mouse(btn, MouseAction::Motion, (row, col), ev.modifiers, 1, cx);
            }
        }
        self.rt.last_mouse_cell = Some((row, col));
    }

    pub(super) fn on_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(btn) = self.rt.pressed_button.take()
            && let Some((row, col, _)) = self.mouse_cell(ev.position)
        {
            self.report_mouse(btn, MouseAction::Release, (row, col), ev.modifiers, 1, cx);
        }
        self.rt.selecting = false;
        self.rt.last_select_pos = None;
    }

    pub(super) fn on_scroll(
        &mut self,
        ev: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row_h = self
            .rt
            .geometry
            .map_or_else(
                || TerminalFont::global(cx).line_height_px(),
                |g| f32::from(g.cell_height),
            )
            .max(1.0);
        let delta_px = f32::from(ev.delta.pixel_delta(px(row_h)).y);
        if delta_px == 0.0 {
            return;
        }
        if self.rt.scroll_remainder_px.signum() != delta_px.signum() {
            self.rt.scroll_remainder_px = 0.0;
        }
        let total = self.rt.scroll_remainder_px + delta_px;
        let whole = (total / row_h).trunc() as i32;
        self.rt.scroll_remainder_px = total - (whole as f32 * row_h);
        if whole == 0 {
            cx.stop_propagation();
            return;
        }
        let (lines, up) = (whole.abs().min(20), whole > 0);
        let modes = self.engine.modes();
        let cleared = self.clear_hovered_link();
        let mut local = false;
        if !ev.modifiers.shift && modes.mouse_tracking {
            let Some((row, col, _)) = self.mouse_cell(ev.position) else {
                return;
            };
            let btn = if up {
                TerminalMouseButton::WheelUp
            } else {
                TerminalMouseButton::WheelDown
            };
            self.report_mouse(
                btn,
                MouseAction::Press,
                (row, col),
                ev.modifiers,
                lines as usize,
                cx,
            );
        } else if !ev.modifiers.shift && modes.alternate_screen && modes.alternate_scroll {
            let key: &[u8] = match (up, modes.app_cursor) {
                (true, true) => b"\x1bOA",
                (false, true) => b"\x1bOB",
                (true, false) => b"\x1b[A",
                (false, false) => b"\x1b[B",
            };
            self.write_pty(key.repeat(lines as usize), cx);
        } else {
            self.engine.scroll(if up { lines } else { -lines });
            local = true;
        }
        cx.stop_propagation();
        if local || cleared {
            cx.notify();
        }
    }
}

/// Pasted text is typed for the program, as in Windows Terminal. Every line
/// break becomes Enter (`\r`), and other control characters are dropped.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut typed = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                chars.next_if_eq(&'\n');
                typed.push('\r');
            }
            '\n' => typed.push('\r'),
            '\t' => typed.push('\t'),
            c if c.is_control() => {}
            c => typed.push(c),
        }
    }
    if typed.is_empty() {
        Vec::new()
    } else if bracketed {
        format!("\x1b[200~{typed}\x1b[201~").into_bytes()
    } else {
        typed.into_bytes()
    }
}

/// Files copied in File Explorer paste as paths, quoted when they contain spaces.
fn paste_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| {
            let s = p.to_string_lossy();
            if s.contains(char::is_whitespace) {
                format!("\"{s}\"")
            } else {
                s.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl EntityInputHandler for TerminalSession {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let b = utf16_byte_range(&self.rt.ime_text, range);
        let t = &self.rt.ime_text;
        *actual = Some(t[..b.start].encode_utf16().count()..t[..b.end].encode_utf16().count());
        Some(t[b].to_owned())
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        (ignore_disabled || matches!(self.status, TerminalStatus::Running)).then(|| {
            UTF16Selection {
                range: self.rt.ime_sel.clone(),
                reversed: false,
            }
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.rt.ime_text.is_empty()).then(|| 0..self.rt.ime_text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.rt.ime_text.clear();
        self.rt.ime_sel = 0..0;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had = !self.rt.ime_text.is_empty();
        self.rt.ime_text.clear();
        self.rt.ime_sel = 0..0;
        if !text.is_empty() && matches!(self.status, TerminalStatus::Running) {
            self.send_input(text.as_bytes().to_vec(), cx);
        } else if had {
            cx.notify();
        }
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
            .map(|r| utf16_byte_range(&self.rt.ime_text, r))
            .unwrap_or(0..self.rt.ime_text.len());
        self.rt.ime_text.replace_range(bytes, text);
        let len = self.rt.ime_text.encode_utf16().count();
        self.rt.ime_sel = selected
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
        self.rt.geometry.map(|g| g.cursor_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.rt.ime_sel.end)
    }
}

fn utf16_byte_range(text: &str, range: Range<usize>) -> Range<usize> {
    let (mut utf16, mut start, mut end) = (0, text.len(), text.len());
    for (byte, ch) in text.char_indices() {
        let next = utf16 + ch.len_utf16();
        if utf16 <= range.start && range.start < next {
            start = byte;
        }
        if utf16 < range.end && range.end <= next {
            end = byte + ch.len_utf8();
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
