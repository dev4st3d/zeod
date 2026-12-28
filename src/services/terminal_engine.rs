//! Alacritty terminal state and protocol handling, independent of the UI and PTY.

use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalColor {
    DefaultForeground,
    DefaultBackground,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalCursorShape {
    Block,
    Beam,
    Underline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TerminalModes {
    pub(crate) app_cursor: bool,
    pub(crate) bracketed_paste: bool,
    pub(crate) focus_reporting: bool,
    pub(crate) mouse_tracking: bool,
    pub(crate) alternate_screen: bool,
    pub(crate) alternate_scroll: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CursorInfo {
    pub(crate) cell: Option<(usize, usize)>,
    pub(crate) wide: bool,
    pub(crate) shape: TerminalCursorShape,
    pub(crate) blinking: bool,
}

/// Precomputed selection span reused across all rows in a frame.
#[derive(Clone, Copy)]
pub(crate) struct SelectionSnapshot(Option<SelectionRange>);

/// Minimal slice of a visible row extracted around a single hover/click cell for link detection.
pub(crate) enum RowLinkContext {
    Hyperlink {
        cols: Range<usize>,
        uri: String,
    },
    Token {
        text: String,
        byte_cols: Vec<(u16, u16)>,
        anchor: usize,
    },
}

pub(crate) mod cell_flags {
    pub(crate) const BOLD: u8 = 1 << 0;
    pub(crate) const ITALIC: u8 = 1 << 1;
    pub(crate) const UNDERLINE: u8 = 1 << 2;
    pub(crate) const STRIKETHROUGH: u8 = 1 << 3;
    pub(crate) const DIM: u8 = 1 << 4;
    pub(crate) const INVERSE: u8 = 1 << 5;
    pub(crate) const WIDE: u8 = 1 << 6;
    pub(crate) const WIDE_SPACER: u8 = 1 << 7;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionKind {
    Simple,
    Semantic,
    Lines,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseButton {
    Left,
    Middle,
    Right,
    None,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MouseModifiers {
    pub(crate) shift: bool,
    pub(crate) alt: bool,
    pub(crate) control: bool,
}

struct EventSender(Arc<Mutex<Vec<Event>>>);

impl EventListener for EventSender {
    fn send_event(&self, event: Event) {
        if matches!(
            event,
            Event::PtyWrite(_)
                | Event::Title(_)
                | Event::ResetTitle
                | Event::Bell
                | Event::ColorRequest(_, _)
                | Event::TextAreaSizeRequest(_)
                | Event::ClipboardStore(_, _)
        ) && let Ok(mut queue) = self.0.lock()
        {
            queue.push(event);
        }
    }
}

#[derive(Clone, Copy)]
struct GridSize {
    rows: u16,
    cols: u16,
}

impl GridSize {
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows: rows.max(1),
            cols: cols.max(2),
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        usize::from(self.rows)
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }
    fn columns(&self) -> usize {
        usize::from(self.cols)
    }
}

pub(crate) struct TerminalEngine {
    term: Term<EventSender>,
    parser: Processor,
    events: Arc<Mutex<Vec<Event>>>,
    content_generation: u64,
    title_generation: u64,
    title: String,
    bell: bool,
    clipboard: Option<String>,
    cell_width: u16,
    cell_height: u16,
    default_foreground: Rgb,
    default_background: Rgb,
}

impl TerminalEngine {
    pub(crate) fn new(rows: u16, cols: u16) -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let config = Config {
            scrolling_history: 10_000,
            kitty_keyboard: false,
            osc52: Osc52::OnlyCopy,
            ..Config::default()
        };
        Self {
            term: Term::new(
                config,
                &GridSize::new(rows, cols),
                EventSender(Arc::clone(&events)),
            ),
            parser: Processor::new(),
            events,
            content_generation: 1,
            title_generation: 0,
            title: String::new(),
            bell: false,
            clipboard: None,
            cell_width: 1,
            cell_height: 1,
            default_foreground: Rgb {
                r: 0xc5,
                g: 0xc8,
                b: 0xc6,
            },
            default_background: Rgb {
                r: 0x1d,
                g: 0x1f,
                b: 0x21,
            },
        }
    }

    #[inline]
    fn bump(&mut self) {
        self.content_generation = self.content_generation.wrapping_add(1);
    }
    pub(crate) fn content_generation(&self) -> u64 {
        self.content_generation
    }
    pub(crate) fn title_generation(&self) -> u64 {
        self.title_generation
    }
    pub(crate) fn title(&self) -> &str {
        &self.title
    }
    pub(crate) fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.bell)
    }
    pub(crate) fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }
    pub(crate) fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }
    pub(crate) fn size(&self) -> (u16, u16) {
        (self.term.screen_lines() as u16, self.term.columns() as u16)
    }
    pub(crate) fn visible_dims(&self) -> (usize, usize) {
        (self.term.screen_lines(), self.term.columns())
    }
    pub(crate) fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }
    #[inline]
    fn screen_line(&self, row: usize) -> Line {
        Line(row as i32 - self.display_offset() as i32)
    }

    /// Responses must be written back to this terminal's PTY without user-input transforms.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut replies = if self.sync_deadline().is_some() {
            self.flush_sync_timeout(Instant::now())
        } else {
            Vec::new()
        };
        if !bytes.is_empty() {
            self.parser.advance(&mut self.term, bytes);
            self.bump();
        }
        replies.extend(self.drain_events());
        replies
    }

    pub(crate) fn flush_sync_timeout(&mut self, now: Instant) -> Vec<u8> {
        if self.sync_deadline().is_some_and(|deadline| deadline <= now) {
            self.parser.stop_sync(&mut self.term);
            self.bump();
        }
        self.drain_events()
    }

    fn drain_events(&mut self) -> Vec<u8> {
        let pending = {
            let Ok(mut q) = self.events.lock() else {
                return Vec::new();
            };
            if q.is_empty() {
                return Vec::new();
            }
            std::mem::take(&mut *q)
        };
        let mut replies = Vec::new();
        for event in pending {
            match event {
                Event::PtyWrite(text) => replies.extend_from_slice(text.as_bytes()),
                Event::Title(title) => {
                    let next: String = title
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(256)
                        .collect();
                    if self.title != next {
                        self.title = next;
                        self.title_generation = self.title_generation.wrapping_add(1);
                    }
                }
                Event::ResetTitle if !self.title.is_empty() => {
                    self.title.clear();
                    self.title_generation = self.title_generation.wrapping_add(1);
                }
                Event::Bell => self.bell = true,
                Event::ColorRequest(i, fmt) => {
                    replies.extend_from_slice(fmt(self.color_rgb(i)).as_bytes())
                }
                Event::TextAreaSizeRequest(fmt) => {
                    let (num_lines, num_cols) = self.size();
                    replies.extend_from_slice(
                        fmt(WindowSize {
                            num_lines,
                            num_cols,
                            cell_width: self.cell_width,
                            cell_height: self.cell_height,
                        })
                        .as_bytes(),
                    );
                }
                Event::ClipboardStore(_, text) if !text.is_empty() => self.clipboard = Some(text),
                _ => {}
            }
        }
        replies
    }

    pub(crate) fn resize(&mut self, rows: u16, cols: u16) {
        self.term.resize(GridSize::new(rows, cols));
        self.bump();
    }

    pub(crate) fn set_cell_size(&mut self, width: u16, height: u16) {
        self.cell_width = width.max(1);
        self.cell_height = height.max(1);
    }

    pub(crate) fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
        let (fg, bg) = (
            Rgb {
                r: fg.0,
                g: fg.1,
                b: fg.2,
            },
            Rgb {
                r: bg.0,
                g: bg.1,
                b: bg.2,
            },
        );
        if self.default_foreground != fg || self.default_background != bg {
            self.default_foreground = fg;
            self.default_background = bg;
            self.bump();
        }
    }

    pub(crate) fn modes(&self) -> TerminalModes {
        let m = self.term.mode();
        TerminalModes {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            focus_reporting: m.contains(TermMode::FOCUS_IN_OUT),
            mouse_tracking: m.intersects(TermMode::MOUSE_MODE),
            alternate_screen: m.contains(TermMode::ALT_SCREEN),
            alternate_scroll: m.contains(TermMode::ALTERNATE_SCROLL),
        }
    }

    pub(crate) fn scroll(&mut self, delta: i32) {
        let before = self.display_offset();
        self.term.scroll_display(Scroll::Delta(delta));
        if self.display_offset() != before {
            self.bump();
        }
    }

    pub(crate) fn scroll_to_bottom(&mut self) {
        if self.display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
            self.bump();
        }
    }

    fn viewport_point(&self, row: usize, col: usize) -> Point {
        Point::new(
            self.screen_line(row.min(self.term.screen_lines() - 1)),
            Column(col.min(self.term.columns() - 1)),
        )
    }

    pub(crate) fn select_start(
        &mut self,
        kind: SelectionKind,
        row: usize,
        col: usize,
        right_half: bool,
    ) {
        let kind = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Semantic => SelectionType::Semantic,
            SelectionKind::Lines => SelectionType::Lines,
            SelectionKind::Block => SelectionType::Block,
        };
        self.term.selection = Some(Selection::new(
            kind,
            self.viewport_point(row, col),
            side(right_half),
        ));
        self.bump();
    }

    pub(crate) fn select_update(&mut self, row: usize, col: usize, right_half: bool) {
        let point = self.viewport_point(row, col);
        if let Some(sel) = self.term.selection.as_mut() {
            sel.update(point, side(right_half));
            self.bump();
        }
    }

    pub(crate) fn select_all(&mut self) {
        let mut sel = Selection::new(
            SelectionType::Simple,
            Point::new(self.term.topmost_line(), Column(0)),
            Side::Left,
        );
        sel.update(
            Point::new(self.term.bottommost_line(), self.term.last_column()),
            Side::Right,
        );
        self.term.selection = Some(sel);
        self.bump();
    }

    pub(crate) fn clear_selection(&mut self) -> bool {
        if self.term.selection.take().is_some() {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|t| !t.is_empty())
    }

    #[cfg(test)]
    pub(crate) fn visible_text(&self) -> String {
        self.term.bounds_to_string(
            self.viewport_point(0, 0),
            self.viewport_point(self.term.screen_lines() - 1, self.term.columns() - 1),
        )
    }

    /// Compute the active selection range once per frame for all row operations.
    pub(crate) fn selection_snapshot(&self) -> SelectionSnapshot {
        SelectionSnapshot(
            self.term
                .selection
                .as_ref()
                .and_then(|s| s.to_range(&self.term)),
        )
    }

    /// O(1) check whether `(row, col)` lies inside the precomputed selection.
    pub(crate) fn is_cell_selected(
        &self,
        selection: SelectionSnapshot,
        row: usize,
        col: usize,
    ) -> bool {
        if selection.0.is_none() || row >= self.term.screen_lines() || col >= self.term.columns() {
            return false;
        }
        let line = self.screen_line(row);
        let flags = self.term.grid()[line][Column(col)].flags;
        cell_is_selected(
            selection.0,
            Point::new(line, Column(col)),
            flags,
            self.term.columns(),
        )
    }

    /// Read cursor state directly from grid + mode without building `renderable_content()`.
    pub(crate) fn cursor_info(&self) -> CursorInfo {
        let grid = self.term.grid();
        let style = self.term.cursor_style();
        let show =
            self.term.mode().contains(TermMode::SHOW_CURSOR) && style.shape != CursorShape::Hidden;
        let cursor_row = grid.cursor.point.line.0 + grid.display_offset() as i32;
        let cols = self.term.columns();
        let cell =
            (show && cursor_row >= 0 && cursor_row < self.term.screen_lines() as i32).then(|| {
                let row = cursor_row as usize;
                let mut col = grid.cursor.point.column.0;
                if col > 0
                    && col < cols
                    && grid[self.screen_line(row)][Column(col)]
                        .flags
                        .contains(Flags::WIDE_CHAR_SPACER)
                {
                    col -= 1;
                }
                (row, col)
            });
        let wide = cell.is_some_and(|(row, col)| {
            col < cols
                && grid[self.screen_line(row)][Column(col)]
                    .flags
                    .contains(Flags::WIDE_CHAR)
        });
        CursorInfo {
            cell,
            wide,
            shape: match style.shape {
                CursorShape::Beam => TerminalCursorShape::Beam,
                CursorShape::Underline => TerminalCursorShape::Underline,
                CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => {
                    TerminalCursorShape::Block
                }
            },
            blinking: style.blinking,
        }
    }

    /// Extract either an OSC 8 hyperlink span or the whitespace-delimited token enclosing `(row, col)`.
    pub(crate) fn link_context_at(&self, row: usize, col: usize) -> Option<RowLinkContext> {
        let cols = self.term.columns();
        if row >= self.term.screen_lines() || col >= cols {
            return None;
        }
        let grid_row = &self.term.grid()[self.screen_line(row)];
        let is_spacer = |c: &Cell| {
            c.flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        };
        let anchor = if is_spacer(&grid_row[Column(col)]) && col > 0 {
            col - 1
        } else {
            col
        };
        let anchor_cell = &grid_row[Column(anchor)];

        if let Some(link) = anchor_cell.hyperlink() {
            let uri = link.uri();
            let mut start = anchor;
            while start > 0
                && grid_row[Column(start - 1)]
                    .hyperlink()
                    .is_some_and(|h| h.uri() == uri)
            {
                start -= 1;
            }
            let mut end = anchor + 1;
            while end < cols
                && grid_row[Column(end)]
                    .hyperlink()
                    .is_some_and(|h| h.uri() == uri)
            {
                end += 1;
            }
            return Some(RowLinkContext::Hyperlink {
                cols: start..end,
                uri: uri.to_owned(),
            });
        }

        let is_blank = |c: &Cell| {
            c.flags.contains(Flags::HIDDEN)
                || (!is_spacer(c)
                    && c.c.is_whitespace()
                    && c.zerowidth().is_none_or(<[char]>::is_empty))
        };
        if is_blank(anchor_cell) {
            return None;
        }

        let mut left = anchor;
        while left > 0 && !is_blank(&grid_row[Column(left - 1)]) {
            left -= 1;
        }
        let mut right = anchor + 1;
        while right < cols && !is_blank(&grid_row[Column(right)]) {
            right += 1;
        }

        let mut text = String::with_capacity(right - left);
        let mut byte_cols = Vec::with_capacity(right - left);
        for c in left..right {
            let cell = &grid_row[Column(c)];
            if is_spacer(cell) {
                continue;
            }
            let end_col = (c + if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            })
            .min(cols);
            let before = text.len();
            text.push(cell.c);
            if let Some(zw) = cell.zerowidth() {
                text.extend(zw);
            }
            for _ in before..text.len() {
                byte_cols.push((c as u16, end_col as u16));
            }
        }
        (!text.is_empty()).then_some(RowLinkContext::Token {
            text,
            byte_cols,
            anchor,
        })
    }

    /// Zero-allocation hash of a visible row's rendered content and visual overlays.
    pub(crate) fn row_hash(
        &self,
        row: usize,
        max_cols: usize,
        selection: SelectionSnapshot,
        block_cursor_col: Option<usize>,
        hover_cols: Option<&Range<usize>>,
    ) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf29ce484222325;
        const FNV_PRIME: u64 = 0x100000001b3;
        #[inline]
        fn mix(h: &mut u64, v: u64) {
            *h ^= v;
            *h = h.wrapping_mul(FNV_PRIME);
        }
        #[inline]
        fn color_tag(c: TerminalColor) -> u64 {
            match c {
                TerminalColor::DefaultForeground => 1,
                TerminalColor::DefaultBackground => 2,
                TerminalColor::Indexed(i) => 0x100 | u64::from(i),
                TerminalColor::Rgb(r, g, b) => {
                    0x200 | (u64::from(r) << 24) | (u64::from(g) << 16) | (u64::from(b) << 8)
                }
            }
        }
        let mut hash = FNV_OFFSET;
        let cols = self.term.columns().min(max_cols);
        if row >= self.term.screen_lines() {
            return hash;
        }
        let line = self.screen_line(row);
        mix(&mut hash, cols as u64);
        mix(&mut hash, block_cursor_col.map_or(u64::MAX, |c| c as u64));
        if let Some(hover) = hover_cols {
            mix(&mut hash, ((hover.start as u64) << 16) | (hover.end as u64));
        }
        let grid_row = &self.term.grid()[line];
        for col in 0..cols {
            let cell = &grid_row[Column(col)];
            let flags = cell.flags;
            let selected =
                cell_is_selected(selection.0, Point::new(line, Column(col)), flags, cols);
            let hidden = flags.contains(Flags::HIDDEN);
            mix(&mut hash, (if hidden { ' ' } else { cell.c }) as u64);
            if !hidden && let Some(zw) = cell.zerowidth() {
                for &extra in zw {
                    mix(&mut hash, extra as u64);
                }
            }
            mix(&mut hash, color_tag(self.render_color(cell.fg)));
            mix(&mut hash, color_tag(self.render_color(cell.bg)));
            mix(
                &mut hash,
                u64::from(pack_cell_flags(flags)) | (u64::from(selected) << 8),
            );
        }
        hash
    }

    /// Iterate cells of a visible row without heap allocation for dirty-row shaping.
    pub(crate) fn for_each_row_cell(
        &self,
        row: usize,
        max_cols: usize,
        selection: SelectionSnapshot,
        mut visit: impl FnMut(usize, char, &[char], TerminalColor, TerminalColor, u8, bool),
    ) {
        if row >= self.term.screen_lines() {
            return;
        }
        let cols = self.term.columns().min(max_cols);
        let line = self.screen_line(row);
        let grid_row = &self.term.grid()[line];
        for col in 0..cols {
            let cell = &grid_row[Column(col)];
            let flags = cell.flags;
            let selected =
                cell_is_selected(selection.0, Point::new(line, Column(col)), flags, cols);
            let spacer =
                flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            let (ch, zw) = if flags.contains(Flags::HIDDEN) || spacer {
                (' ', &[][..])
            } else {
                (
                    if cell.c == '\t' { ' ' } else { cell.c },
                    cell.zerowidth().unwrap_or_default(),
                )
            };
            visit(
                col,
                ch,
                zw,
                self.render_color(cell.fg),
                self.render_color(cell.bg),
                pack_cell_flags(flags),
                selected,
            );
        }
    }

    /// Encode xterm mouse protocols. Shift always reserves the gesture for local selection.
    pub(crate) fn mouse_report(
        &self,
        button: MouseButton,
        action: MouseAction,
        row: usize,
        col: usize,
        modifiers: MouseModifiers,
    ) -> Option<Vec<u8>> {
        let mode = self.term.mode();
        if modifiers.shift || !mode.intersects(TermMode::MOUSE_MODE) {
            return None;
        }
        if matches!(button, MouseButton::WheelUp | MouseButton::WheelDown)
            && action != MouseAction::Press
        {
            return None;
        }
        if action == MouseAction::Motion
            && !mode.contains(TermMode::MOUSE_MOTION)
            && !(mode.contains(TermMode::MOUSE_DRAG) && button != MouseButton::None)
        {
            return None;
        }
        if button == MouseButton::None && action != MouseAction::Motion {
            return None;
        }
        let mut code = match button {
            MouseButton::Left => 0_u8,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::None => 3,
            MouseButton::WheelUp => 64,
            MouseButton::WheelDown => 65,
        };
        let sgr = mode.contains(TermMode::SGR_MOUSE);
        if action == MouseAction::Release && !sgr {
            code = 3;
        } else if action == MouseAction::Motion {
            code += 32;
        }
        code += u8::from(modifiers.alt) * 8 + u8::from(modifiers.control) * 16;
        let (row, col) = (
            row.min(self.term.screen_lines() - 1),
            col.min(self.term.columns() - 1),
        );
        if sgr {
            let suffix = if action == MouseAction::Release {
                'm'
            } else {
                'M'
            };
            return Some(format!("\x1b[<{code};{};{}{suffix}", col + 1, row + 1).into_bytes());
        }
        let utf8 = mode.contains(TermMode::UTF8_MOUSE);
        let max_coord = if utf8 { 2015 } else { 223 };
        if row >= max_coord || col >= max_coord {
            return None;
        }
        let mut bytes = vec![0x1b, b'[', b'M', code + 32];
        for coord in [col, row] {
            let encoded = coord as u32 + 33;
            if utf8 {
                let mut buf = [0; 4];
                bytes.extend_from_slice(char::from_u32(encoded)?.encode_utf8(&mut buf).as_bytes());
            } else {
                bytes.push(encoded as u8);
            }
        }
        Some(bytes)
    }

    fn render_color(&self, color: Color) -> TerminalColor {
        let index = match color {
            Color::Spec(c) => return TerminalColor::Rgb(c.r, c.g, c.b),
            Color::Indexed(i) => usize::from(i),
            Color::Named(name) => name as usize,
        };
        if let Some(c) = self.term.colors()[index] {
            return TerminalColor::Rgb(c.r, c.g, c.b);
        }
        match color {
            Color::Named(NamedColor::Background) => TerminalColor::DefaultBackground,
            Color::Named(
                NamedColor::Foreground
                | NamedColor::BrightForeground
                | NamedColor::DimForeground
                | NamedColor::Cursor,
            ) => TerminalColor::DefaultForeground,
            Color::Indexed(i) => TerminalColor::Indexed(i),
            Color::Named(name) if (name as usize) < 16 => TerminalColor::Indexed(name as u8),
            Color::Named(_) => {
                let c = self.color_rgb(index);
                TerminalColor::Rgb(c.r, c.g, c.b)
            }
            Color::Spec(_) => unreachable!(),
        }
    }

    fn color_rgb(&self, index: usize) -> Rgb {
        if index < alacritty_terminal::term::color::COUNT
            && let Some(c) = self.term.colors()[index]
        {
            return c;
        }
        if index < 16
            && let Some((r, g, b)) = crate::theme::terminal_ansi_rgb(index as u8)
        {
            return Rgb { r, g, b };
        }
        if index < 256 {
            let (r, g, b) = xterm_color(index as u8);
            return Rgb { r, g, b };
        }
        if index == NamedColor::Background as usize {
            return self.default_background;
        }
        if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) {
            let idx = (index - NamedColor::DimBlack as usize) as u8;
            let (r, g, b) =
                crate::theme::terminal_ansi_rgb(idx).unwrap_or_else(|| xterm_color(idx));
            let bg = self.default_background;
            let dim = |fg: u8, bg: u8| {
                (f32::from(bg) + (f32::from(fg) - f32::from(bg)) * 0.66).round() as u8
            };
            return Rgb {
                r: dim(r, bg.r),
                g: dim(g, bg.g),
                b: dim(b, bg.b),
            };
        }
        self.default_foreground
    }
}

#[inline]
fn pack_cell_flags(flags: Flags) -> u8 {
    let mut bits = 0_u8;
    if flags.contains(Flags::BOLD) {
        bits |= cell_flags::BOLD;
    }
    if flags.contains(Flags::ITALIC) {
        bits |= cell_flags::ITALIC;
    }
    if flags.intersects(Flags::ALL_UNDERLINES) {
        bits |= cell_flags::UNDERLINE;
    }
    if flags.contains(Flags::STRIKEOUT) {
        bits |= cell_flags::STRIKETHROUGH;
    }
    if flags.contains(Flags::DIM) {
        bits |= cell_flags::DIM;
    }
    if flags.contains(Flags::INVERSE) {
        bits |= cell_flags::INVERSE;
    }
    if flags.contains(Flags::WIDE_CHAR) {
        bits |= cell_flags::WIDE;
    }
    if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
        bits |= cell_flags::WIDE_SPACER;
    }
    bits
}

#[inline]
fn cell_is_selected(sel: Option<SelectionRange>, point: Point, flags: Flags, cols: usize) -> bool {
    let Some(sel) = sel else { return false };
    sel.contains(point)
        || (flags.contains(Flags::WIDE_CHAR)
            && point.column.0 + 1 < cols
            && sel.contains(Point::new(point.line, point.column + 1)))
        || (flags.contains(Flags::WIDE_CHAR_SPACER)
            && point.column.0 > 0
            && sel.contains(Point::new(point.line, point.column - 1)))
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

pub(crate) fn xterm_color(index: u8) -> (u8, u8, u8) {
    const ANSI: [(u8, u8, u8); 16] = [
        (0x1d, 0x1f, 0x21),
        (0xcc, 0x66, 0x66),
        (0xb5, 0xbd, 0x68),
        (0xf0, 0xc6, 0x74),
        (0x81, 0xa2, 0xbe),
        (0xb2, 0x94, 0xbb),
        (0x8a, 0xbe, 0xb7),
        (0xc5, 0xc8, 0xc6),
        (0x66, 0x66, 0x66),
        (0xd5, 0x4e, 0x53),
        (0xb9, 0xca, 0x4a),
        (0xe7, 0xc5, 0x47),
        (0x7a, 0xa6, 0xda),
        (0xc3, 0x97, 0xd8),
        (0x70, 0xc0, 0xb1),
        (0xea, 0xea, 0xea),
    ];
    if index < 16 {
        return ANSI[usize::from(index)];
    }
    if index < 232 {
        let cube = index - 16;
        let c = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        return (c(cube / 36), c((cube % 36) / 6), c(cube % 6));
    }
    let g = 8 + (index - 232) * 10;
    (g, g, g)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(e: &TerminalEngine, button: MouseButton, action: MouseAction) -> Option<Vec<u8>> {
        e.mouse_report(button, action, 2, 4, MouseModifiers::default())
    }

    #[test]
    fn queries_modes_alt_screen_bell_and_osc8_work() {
        let mut e = TerminalEngine::new(24, 80);
        assert!(e.feed(b"hello\x1b[").is_empty());
        assert_eq!(e.feed(b"6n"), b"\x1b[1;6R");
        assert_eq!(e.feed(b"\x1b[7;19H\x1b[6n"), b"\x1b[7;19R");
        assert_eq!(e.cursor_info().cell, Some((6, 18)));

        e.feed(b"\x1b[?1h\x1b[?2004h\x1b[?1002h");
        let modes = e.modes();
        assert!(modes.app_cursor && modes.bracketed_paste && modes.mouse_tracking);

        e.feed(b"\x1b[?1049h\x1b[Halternate\x07");
        assert!(
            e.modes().alternate_screen
                && e.take_bell()
                && e.visible_text().starts_with("alternate")
        );
        e.feed(b"\x1b[?1049l");
        assert!(!e.modes().alternate_screen && e.visible_text().starts_with("hello"));

        e.feed(b"\x1b[2;1H\x1b]8;;https://example.com\x07link\x1b]8;;\x07 plain");
        assert!(matches!(
            e.link_context_at(1, 0),
            Some(RowLinkContext::Hyperlink { cols, uri }) if cols == (0..4) && uri == "https://example.com"
        ));
        assert!(e.link_context_at(1, 4).is_none());
    }

    #[test]
    fn unicode_wide_cells_styles_and_cursor_shapes() {
        let mut e = TerminalEngine::new(4, 20);
        let bytes = "e\u{301}界".as_bytes();
        e.feed(&bytes[..2]);
        e.feed(&bytes[2..]);
        e.feed(b"\x1b[1;2;3;4;9;38;2;10;20;30;48;5;123mX");
        let sel = e.selection_snapshot();
        let mut cells = Vec::new();
        e.for_each_row_cell(0, 4, sel, |col, ch, zw, fg, bg, flags, _| {
            cells.push((col, ch, zw.to_vec(), fg, bg, flags))
        });
        assert_eq!((cells[0].1, cells[0].2.as_slice()), ('e', &['\u{301}'][..]));
        assert_eq!(cells[1].1, '界');
        assert_ne!(cells[1].5 & cell_flags::WIDE, 0);
        assert_ne!(cells[2].5 & cell_flags::WIDE_SPACER, 0);
        assert_eq!(
            (cells[3].3, cells[3].4),
            (TerminalColor::Rgb(10, 20, 30), TerminalColor::Indexed(123))
        );
        let all = cell_flags::BOLD
            | cell_flags::DIM
            | cell_flags::ITALIC
            | cell_flags::UNDERLINE
            | cell_flags::STRIKETHROUGH;
        assert_eq!(cells[3].5 & all, all);

        e.feed(b"\x1b[1;3H");
        assert_eq!(e.cursor_info().cell, Some((0, 1)));
        e.feed(b"\x1b[?25l");
        assert_eq!(e.cursor_info().cell, None);
        e.feed(b"\x1b[?25h\x1b[5 q");
        let cursor = e.cursor_info();
        assert_eq!(cursor.shape, TerminalCursorShape::Beam);
        assert!(cursor.blinking);
    }

    #[test]
    fn selection_and_scrollback_preserve_coordinates_and_wide_text() {
        let mut e = TerminalEngine::new(2, 20);
        e.feed("hello world\r\n界 e\u{301}\r\nthird".as_bytes());
        e.scroll(1);
        assert_eq!(e.display_offset(), 1);
        e.select_start(SelectionKind::Semantic, 0, 0, false);
        assert_eq!(e.selected_text().as_deref(), Some("hello"));
        let sel = e.selection_snapshot();
        assert!(e.is_cell_selected(sel, 0, 0) && !e.is_cell_selected(sel, 0, 10));
        e.feed(b"\r\nfourth");
        assert_eq!(e.selected_text().as_deref(), Some("hello"));
        e.select_start(SelectionKind::Simple, 0, 1, false);
        e.select_update(0, 3, true);
        assert!(e.selected_text().is_some());
        e.select_all();
        let all = e.selected_text().unwrap();
        assert!(all.contains("hello") && all.contains("fourth"));
        e.clear_selection();
        assert_eq!(e.selected_text(), None);
        e.scroll_to_bottom();
        assert_eq!(e.display_offset(), 0);
    }

    #[test]
    fn mouse_reporting_encodes_sgr_legacy_and_utf8() {
        let mut e = TerminalEngine::new(300, 300);
        assert_eq!(report(&e, MouseButton::Left, MouseAction::Press), None);
        e.feed(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(
            report(&e, MouseButton::Left, MouseAction::Press).unwrap(),
            b"\x1b[<0;5;3M"
        );
        assert_eq!(
            report(&e, MouseButton::Left, MouseAction::Release).unwrap(),
            b"\x1b[<0;5;3m"
        );
        assert_eq!(
            report(&e, MouseButton::WheelUp, MouseAction::Press).unwrap(),
            b"\x1b[<64;5;3M"
        );
        assert_eq!(
            e.mouse_report(
                MouseButton::Left,
                MouseAction::Press,
                2,
                4,
                MouseModifiers {
                    shift: true,
                    ..Default::default()
                }
            ),
            None
        );
        e.feed(b"\x1b[?1006l\x1b[?1005h");
        assert_eq!(
            e.mouse_report(
                MouseButton::Left,
                MouseAction::Press,
                0,
                223,
                MouseModifiers::default()
            )
            .unwrap(),
            "\x1b[M \u{100}!".as_bytes()
        );
    }

    #[test]
    fn osc52_writes_reach_clipboard_while_reads_and_invalid_payloads_do_not() {
        let mut e = TerminalEngine::new(4, 20);
        assert!(
            e.feed(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;p;d29ybGQ=\x1b\\")
                .is_empty()
        );
        assert_eq!(e.take_clipboard().as_deref(), Some("world"));
        assert!(e.feed(b"\x1b]52;c;?\x07").is_empty());
        e.feed(b"\x1b]52;c;\x07\x1b]52;c;not base64!\x07");
        assert_eq!(e.take_clipboard(), None);
        e.feed("\x1b]52;c;bGluZSAx4oCUCmxpbmUgMg==\x07".as_bytes());
        assert_eq!(e.take_clipboard().as_deref(), Some("line 1—\nline 2"));
    }

    #[test]
    fn synchronized_output_is_atomic_and_timeout_flushes_interrupted_frames() {
        let mut e = TerminalEngine::new(4, 20);
        e.feed(b"old");
        e.parser.advance(&mut e.term, b"\x1b[?2026h\rnew\x1b[6n");
        let deadline = e.sync_deadline().unwrap();
        assert!(e.visible_text().starts_with("old"));
        assert!(
            e.flush_sync_timeout(deadline - std::time::Duration::from_nanos(1))
                .is_empty()
        );
        assert_eq!(e.flush_sync_timeout(deadline), b"\x1b[1;4R");
        assert!(e.visible_text().starts_with("new") && e.sync_deadline().is_none());
        e.parser
            .advance(&mut e.term, b"\x1b[?2026h\rnext\x1b[?2026l");
        assert!(e.visible_text().starts_with("next"));
    }
}
