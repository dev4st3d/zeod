//! Alacritty terminal state and protocol handling, independent of the UI and PTY.

use std::borrow::Cow;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalColor {
    DefaultForeground,
    DefaultBackground,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalCell {
    pub(crate) text: Cow<'static, str>,
    pub(crate) fg: TerminalColor,
    pub(crate) bg: TerminalColor,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
    pub(crate) dim: bool,
    pub(crate) inverse: bool,
    pub(crate) selected: bool,
    pub(crate) wide: bool,
    pub(crate) wide_spacer: bool,
    pub(crate) hyperlink: Option<Arc<str>>,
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
    pub(crate) app_keypad: bool,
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

struct EventSender(mpsc::Sender<Event>);

impl EventListener for EventSender {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(_)
            | Event::Title(_)
            | Event::ResetTitle
            | Event::Bell
            | Event::ColorRequest(_, _)
            | Event::TextAreaSizeRequest(_)
            | Event::ClipboardStore(_, _) => {
                let _ = self.0.send(event);
            }
            // Programs may never read the clipboard. Cursor and repaint events
            // are represented by the next snapshot, without queueing.
            Event::ClipboardLoad(_, _)
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange
            | Event::Wakeup
            | Event::Exit
            | Event::ChildExit(_) => {}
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
    events: mpsc::Receiver<Event>,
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
        let (sender, events) = mpsc::channel();
        let config = Config {
            scrolling_history: 10_000,
            // Do not advertise input protocols the UI does not encode.
            kitty_keyboard: false,
            // Programs that capture the mouse (fullscreen TUIs, tmux, Neovim,
            // and anything behind SSH) copy their own selections with OSC 52.
            // Reads stay denied so output can never collect clipboard contents.
            osc52: Osc52::OnlyCopy,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &GridSize::new(rows, cols), EventSender(sender)),
            parser: Processor::new(),
            events,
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

    /// Responses must be written back to this terminal's PTY without user-input transforms.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut replies = if self.sync_deadline().is_some() {
            self.flush_sync_timeout(Instant::now())
        } else {
            Vec::new()
        };
        self.parser.advance(&mut self.term, bytes);
        replies.extend(self.drain_events());
        replies
    }

    /// The UI schedules a wakeup here so an interrupted synchronized redraw cannot freeze output.
    pub(crate) fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    pub(crate) fn flush_sync_timeout(&mut self, now: Instant) -> Vec<u8> {
        if self.sync_deadline().is_some_and(|deadline| deadline <= now) {
            self.parser.stop_sync(&mut self.term);
        }
        self.drain_events()
    }

    fn drain_events(&mut self) -> Vec<u8> {
        let mut replies = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::PtyWrite(text) => replies.extend_from_slice(text.as_bytes()),
                Event::Title(title) => {
                    self.title = title
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(256)
                        .collect();
                }
                Event::ResetTitle => self.title.clear(),
                Event::Bell => self.bell = true,
                Event::ColorRequest(index, format) => {
                    replies.extend_from_slice(format(self.color_rgb(index)).as_bytes());
                }
                Event::TextAreaSizeRequest(format) => {
                    let (rows, cols) = self.size();
                    replies.extend_from_slice(
                        format(WindowSize {
                            num_lines: rows,
                            num_cols: cols,
                            cell_width: self.cell_width,
                            cell_height: self.cell_height,
                        })
                        .as_bytes(),
                    );
                }
                // Windows has one clipboard, so the X11 primary selection
                // (`p`/`s`) lands there too. An empty write would only erase
                // what the user copied, so it is ignored.
                Event::ClipboardStore(_, text) if !text.is_empty() => self.clipboard = Some(text),
                Event::ClipboardStore(_, _)
                | Event::ClipboardLoad(_, _)
                | Event::MouseCursorDirty
                | Event::CursorBlinkingChange
                | Event::Wakeup
                | Event::Exit
                | Event::ChildExit(_) => {}
            }
        }
        replies
    }

    pub(crate) fn resize(&mut self, rows: u16, cols: u16) {
        self.term.resize(GridSize::new(rows, cols));
    }

    pub(crate) fn size(&self) -> (u16, u16) {
        (self.term.screen_lines() as u16, self.term.columns() as u16)
    }

    pub(crate) fn set_cell_size(&mut self, width: u16, height: u16) {
        self.cell_width = width.max(1);
        self.cell_height = height.max(1);
    }

    pub(crate) fn set_default_colors(
        &mut self,
        foreground: (u8, u8, u8),
        background: (u8, u8, u8),
    ) {
        self.default_foreground = Rgb {
            r: foreground.0,
            g: foreground.1,
            b: foreground.2,
        };
        self.default_background = Rgb {
            r: background.0,
            g: background.1,
            b: background.2,
        };
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    /// Returns whether the terminal rang the bell (`\x07`) since the last check.
    pub(crate) fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.bell)
    }

    /// Text a program asked to copy (OSC 52) since the last check; the latest write wins.
    pub(crate) fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }

    pub(crate) fn modes(&self) -> TerminalModes {
        let mode = self.term.mode();
        TerminalModes {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
            mouse_tracking: mode.intersects(TermMode::MOUSE_MODE),
            alternate_screen: mode.contains(TermMode::ALT_SCREEN),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        }
    }

    pub(crate) fn scroll(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }

    pub(crate) fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    pub(crate) fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    fn viewport_point(&self, row: usize, col: usize) -> Point {
        Point::new(
            Line(row.min(self.term.screen_lines() - 1) as i32 - self.display_offset() as i32),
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
    }

    pub(crate) fn select_update(&mut self, row: usize, col: usize, right_half: bool) {
        let point = self.viewport_point(row, col);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side(right_half));
        }
    }

    pub(crate) fn select_all(&mut self) {
        let mut selection = Selection::new(
            SelectionType::Simple,
            Point::new(self.term.topmost_line(), Column(0)),
            Side::Left,
        );
        selection.update(
            Point::new(self.term.bottommost_line(), self.term.last_column()),
            Side::Right,
        );
        self.term.selection = Some(selection);
    }

    pub(crate) fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    #[cfg(test)]
    pub(crate) fn visible_text(&self) -> String {
        self.term.bounds_to_string(
            self.viewport_point(0, 0),
            self.viewport_point(self.term.screen_lines() - 1, self.term.columns() - 1),
        )
    }

    /// Fast check for Ctrl+hover probing so blank cells avoid row extraction.
    pub(crate) fn cell_is_blank(&self, row: usize, col: usize) -> bool {
        if row >= self.term.screen_lines() || col >= self.term.columns() {
            return true;
        }
        let grid = self.term.grid();
        let line = Line(row as i32 - grid.display_offset() as i32);
        let cell = &grid[line][Column(col)];
        cell.hyperlink().is_none()
            && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && cell.c.is_whitespace()
            && cell.zerowidth().is_none_or(<[char]>::is_empty)
    }

    pub(crate) fn visible_dims(&self) -> (usize, usize) {
        (self.term.screen_lines(), self.term.columns())
    }

    pub(crate) fn cursor_info(&self) -> CursorInfo {
        let content = self.term.renderable_content();
        let cursor_row = content.cursor.point.line.0 + content.display_offset as i32;
        let cell = (content.cursor.shape != CursorShape::Hidden
            && cursor_row >= 0
            && cursor_row < self.term.screen_lines() as i32)
            .then_some((cursor_row as usize, content.cursor.point.column.0));
        let wide = cell.is_some_and(|(row, col)| {
            let grid = self.term.grid();
            let line = Line(row as i32 - grid.display_offset() as i32);
            col < self.term.columns() && grid[line][Column(col)].flags.contains(Flags::WIDE_CHAR)
        });
        CursorInfo {
            cell,
            wide,
            shape: match content.cursor.shape {
                CursorShape::Beam => TerminalCursorShape::Beam,
                CursorShape::Underline => TerminalCursorShape::Underline,
                CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => {
                    TerminalCursorShape::Block
                }
            },
            blinking: self.term.cursor_style().blinking,
        }
    }

    /// Zero-allocation hash of a visible row's rendered content and visual overlays.
    pub(crate) fn row_hash(
        &self,
        row: usize,
        max_cols: usize,
        block_cursor_col: Option<usize>,
        hover_cols: Option<&std::ops::Range<usize>>,
    ) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf29ce484222325;
        const FNV_PRIME: u64 = 0x100000001b3;
        #[inline]
        fn mix(hash: &mut u64, value: u64) {
            *hash ^= value;
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
        #[inline]
        fn color_tag(color: TerminalColor) -> u64 {
            match color {
                TerminalColor::DefaultForeground => 1,
                TerminalColor::DefaultBackground => 2,
                TerminalColor::Indexed(index) => 0x100 | u64::from(index),
                TerminalColor::Rgb(r, g, b) => {
                    0x200 | (u64::from(r) << 24) | (u64::from(g) << 16) | (u64::from(b) << 8)
                }
            }
        }
        let mut hash = FNV_OFFSET;
        let grid = self.term.grid();
        let cols = self.term.columns().min(max_cols);
        if row >= self.term.screen_lines() {
            return hash;
        }
        let line = Line(row as i32 - grid.display_offset() as i32);
        let selection = self
            .term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term));
        mix(&mut hash, cols as u64);
        mix(&mut hash, block_cursor_col.map_or(u64::MAX, |c| c as u64));
        if let Some(hover) = hover_cols {
            mix(&mut hash, (hover.start as u64) << 16 | (hover.end as u64));
        }
        let grid_row = &grid[line];
        for col in 0..cols {
            let cell = &grid_row[Column(col)];
            let flags = cell.flags;
            let point = Point::new(line, Column(col));
            let selected = cell_is_selected(selection, point, flags, cols);
            let hidden = flags.contains(Flags::HIDDEN);
            let ch = if hidden { ' ' } else { cell.c };
            mix(&mut hash, ch as u64);
            if !hidden && let Some(zw) = cell.zerowidth() {
                for &extra in zw {
                    mix(&mut hash, extra as u64);
                }
            }
            mix(&mut hash, color_tag(self.render_color(cell.fg)));
            mix(&mut hash, color_tag(self.render_color(cell.bg)));
            let style_bits = u64::from(pack_cell_flags(flags)) | (u64::from(selected) << 8);
            mix(&mut hash, style_bits);
        }
        hash
    }

    /// Iterate cells of a visible row without heap allocation for dirty-row shaping.
    pub(crate) fn for_each_row_cell(
        &self,
        row: usize,
        max_cols: usize,
        mut visit: impl FnMut(usize, char, &[char], TerminalColor, TerminalColor, u8, bool),
    ) {
        if row >= self.term.screen_lines() {
            return;
        }
        let grid = self.term.grid();
        let cols = self.term.columns().min(max_cols);
        let line = Line(row as i32 - grid.display_offset() as i32);
        let selection = self
            .term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term));
        let grid_row = &grid[line];
        for col in 0..cols {
            let cell = &grid_row[Column(col)];
            let flags = cell.flags;
            let point = Point::new(line, Column(col));
            let selected = cell_is_selected(selection, point, flags, cols);
            let wide_spacer =
                flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            let (ch, zw) = if flags.contains(Flags::HIDDEN) || wide_spacer {
                (' ', &[][..])
            } else {
                let c = if cell.c == '\t' { ' ' } else { cell.c };
                (c, cell.zerowidth().unwrap_or_default())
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

    /// Snapshot a single visible viewport row without copying the entire screen.
    pub(crate) fn row_cells(&self, row: usize) -> Option<Vec<TerminalCell>> {
        if row >= self.term.screen_lines() {
            return None;
        }
        let grid = self.term.grid();
        let line = Line(row as i32 - grid.display_offset() as i32);
        let cols = self.term.columns();
        let mut cells = Vec::with_capacity(cols);
        let mut last_hyperlink: Option<Arc<str>> = None;
        for col in 0..cols {
            let cell = &grid[line][Column(col)];
            cells.push(self.build_cell(cell, false, &mut last_hyperlink));
        }
        Some(cells)
    }

    fn build_cell(
        &self,
        cell: &alacritty_terminal::term::cell::Cell,
        selected: bool,
        last_hyperlink: &mut Option<Arc<str>>,
    ) -> TerminalCell {
        let flags = cell.flags;
        let wide_spacer =
            flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
        let text = if flags.contains(Flags::HIDDEN) || wide_spacer {
            Cow::Borrowed("")
        } else {
            cell_text(cell.c, cell.zerowidth().unwrap_or_default())
        };
        let hyperlink = cell.hyperlink().map(|link| {
            if let Some(existing) = last_hyperlink
                && existing.as_ref() == link.uri()
            {
                Arc::clone(existing)
            } else {
                let shared: Arc<str> = Arc::from(link.uri());
                *last_hyperlink = Some(Arc::clone(&shared));
                shared
            }
        });
        TerminalCell {
            text,
            fg: self.render_color(cell.fg),
            bg: self.render_color(cell.bg),
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            underline: flags.intersects(Flags::ALL_UNDERLINES),
            strikethrough: flags.contains(Flags::STRIKEOUT),
            dim: flags.contains(Flags::DIM),
            inverse: flags.contains(Flags::INVERSE),
            selected,
            wide: flags.contains(Flags::WIDE_CHAR),
            wide_spacer,
            hyperlink,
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
        let wheel = matches!(button, MouseButton::WheelUp | MouseButton::WheelDown);
        if wheel && action != MouseAction::Press {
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
        let row = row.min(self.term.screen_lines() - 1);
        let col = col.min(self.term.columns() - 1);
        if sgr {
            let suffix = if action == MouseAction::Release {
                'm'
            } else {
                'M'
            };
            return Some(format!("\x1b[<{code};{};{}{suffix}", col + 1, row + 1).into_bytes());
        }
        let utf8 = mode.contains(TermMode::UTF8_MOUSE);
        let max_coordinate = if utf8 { 2015 } else { 223 };
        if row >= max_coordinate || col >= max_coordinate {
            return None;
        }
        let mut bytes = vec![0x1b, b'[', b'M', code + 32];
        for coordinate in [col, row] {
            let encoded = coordinate as u32 + 33;
            if utf8 {
                let character = char::from_u32(encoded)?;
                let mut buffer = [0; 4];
                bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            } else {
                bytes.push(encoded as u8);
            }
        }
        Some(bytes)
    }

    fn render_color(&self, color: Color) -> TerminalColor {
        let index = match color {
            Color::Spec(color) => return TerminalColor::Rgb(color.r, color.g, color.b),
            Color::Indexed(index) => usize::from(index),
            Color::Named(name) => name as usize,
        };
        if let Some(color) = self.term.colors()[index] {
            return TerminalColor::Rgb(color.r, color.g, color.b);
        }
        match color {
            Color::Named(NamedColor::Background) => TerminalColor::DefaultBackground,
            Color::Named(
                NamedColor::Foreground
                | NamedColor::BrightForeground
                | NamedColor::DimForeground
                | NamedColor::Cursor,
            ) => TerminalColor::DefaultForeground,
            Color::Indexed(index) => TerminalColor::Indexed(index),
            Color::Named(name) if (name as usize) < 16 => TerminalColor::Indexed(name as u8),
            Color::Named(_) => {
                let color = self.color_rgb(index);
                TerminalColor::Rgb(color.r, color.g, color.b)
            }
            Color::Spec(_) => unreachable!(),
        }
    }

    fn color_rgb(&self, index: usize) -> Rgb {
        if index < alacritty_terminal::term::color::COUNT
            && let Some(color) = self.term.colors()[index]
        {
            return color;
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
            let ansi_idx = (index - NamedColor::DimBlack as usize) as u8;
            let (r, g, b) =
                crate::theme::terminal_ansi_rgb(ansi_idx).unwrap_or_else(|| xterm_color(ansi_idx));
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
fn cell_is_selected(
    selection: Option<alacritty_terminal::selection::SelectionRange>,
    point: Point,
    flags: Flags,
    cols: usize,
) -> bool {
    let Some(selection) = selection else {
        return false;
    };
    if selection.contains(point) {
        return true;
    }
    if flags.contains(Flags::WIDE_CHAR) && point.column.0 + 1 < cols {
        return selection.contains(Point::new(point.line, point.column + 1));
    }
    if flags.contains(Flags::WIDE_CHAR_SPACER) && point.column.0 > 0 {
        return selection.contains(Point::new(point.line, point.column - 1));
    }
    false
}

fn cell_text(character: char, zerowidth: &[char]) -> Cow<'static, str> {
    const PRINTABLE_ASCII: &str = r##" !"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\]^_`abcdefghijklmnopqrstuvwxyz{|}~"##;
    let character = if character == '\t' { ' ' } else { character };
    if zerowidth.is_empty() && (' '..='~').contains(&character) {
        let index = character as usize - usize::from(b' ');
        return Cow::Borrowed(&PRINTABLE_ASCII[index..index + 1]);
    }
    let capacity = character.len_utf8()
        + zerowidth
            .iter()
            .map(|character| character.len_utf8())
            .sum::<usize>();
    let mut text = String::with_capacity(capacity);
    text.push(character);
    text.extend(zerowidth);
    Cow::Owned(text)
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
        let component = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
        return (
            component(cube / 36),
            component((cube % 36) / 6),
            component(cube % 6),
        );
    }
    let gray = 8 + (index - 232) * 10;
    (gray, gray, gray)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(
        engine: &TerminalEngine,
        button: MouseButton,
        action: MouseAction,
    ) -> Option<Vec<u8>> {
        engine.mouse_report(button, action, 2, 4, MouseModifiers::default())
    }

    #[test]
    fn queries_modes_alt_screen_bell_and_osc8_work() {
        let mut engine = TerminalEngine::new(24, 80);
        assert!(engine.feed(b"hello\x1b[").is_empty());
        assert_eq!(engine.feed(b"6n"), b"\x1b[1;6R");
        assert_eq!(engine.feed(b"\x1b[7;19H\x1b[6n"), b"\x1b[7;19R");
        assert_eq!(engine.cursor_info().cell, Some((6, 18)));

        engine.feed(b"\x1b[?1h\x1b[?2004h\x1b[?1002h");
        let modes = engine.modes();
        assert!(modes.app_cursor && modes.bracketed_paste && modes.mouse_tracking);

        engine.feed(b"\x1b[?1049h\x1b[Halternate\x07");
        assert!(engine.modes().alternate_screen);
        assert!(engine.take_bell());
        assert!(engine.visible_text().starts_with("alternate"));
        engine.feed(b"\x1b[?1049l");
        assert!(!engine.modes().alternate_screen);
        assert!(engine.visible_text().starts_with("hello"));

        engine.feed(b"\x1b[2;1H\x1b]8;;https://example.com\x07link\x1b]8;;\x07 plain");
        let row = engine.row_cells(1).unwrap();
        assert_eq!(row[0].hyperlink.as_deref(), Some("https://example.com"));
        assert_eq!(row[4].hyperlink, None);
    }

    #[test]
    fn unicode_wide_cells_styles_and_cursor_shapes() {
        let mut engine = TerminalEngine::new(4, 20);
        let bytes = "e\u{301}界".as_bytes();
        engine.feed(&bytes[..2]);
        engine.feed(&bytes[2..]);
        engine.feed(b"\x1b[1;2;3;4;9;38;2;10;20;30;48;5;123mX");
        let row = engine.row_cells(0).unwrap();
        assert_eq!(row[0].text, "e\u{301}");
        assert_eq!(row[1].text, "界");
        assert!(row[1].wide && row[2].wide_spacer);
        assert_eq!(row[3].fg, TerminalColor::Rgb(10, 20, 30));
        assert_eq!(row[3].bg, TerminalColor::Indexed(123));
        assert!(
            row[3].bold && row[3].dim && row[3].italic && row[3].underline && row[3].strikethrough
        );

        engine.feed(b"\x1b[1;3H");
        assert_eq!(engine.cursor_info().cell, Some((0, 1)));
        engine.feed(b"\x1b[?25l");
        assert_eq!(engine.cursor_info().cell, None);
        engine.feed(b"\x1b[?25h\x1b[5 q");
        let cursor = engine.cursor_info();
        assert_eq!(cursor.shape, TerminalCursorShape::Beam);
        assert!(cursor.blinking);
    }

    #[test]
    fn selection_and_scrollback_preserve_coordinates_and_wide_text() {
        let mut engine = TerminalEngine::new(2, 20);
        engine.feed("hello world\r\n界 e\u{301}\r\nthird".as_bytes());
        engine.scroll(1);
        assert_eq!(engine.display_offset(), 1);
        engine.select_start(SelectionKind::Semantic, 0, 0, false);
        assert_eq!(engine.selected_text().as_deref(), Some("hello"));
        engine.feed(b"\r\nfourth");
        assert_eq!(engine.selected_text().as_deref(), Some("hello"));
        engine.select_start(SelectionKind::Simple, 0, 1, false);
        engine.select_update(0, 3, true);
        assert!(engine.selected_text().is_some());
        engine.select_all();
        let all = engine.selected_text().unwrap();
        assert!(all.contains("hello") && all.contains("fourth"));
        engine.clear_selection();
        assert_eq!(engine.selected_text(), None);
        engine.scroll_to_bottom();
        assert_eq!(engine.display_offset(), 0);
    }

    #[test]
    fn mouse_reporting_encodes_sgr_legacy_and_utf8() {
        let mut engine = TerminalEngine::new(300, 300);
        assert_eq!(report(&engine, MouseButton::Left, MouseAction::Press), None);
        engine.feed(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(
            report(&engine, MouseButton::Left, MouseAction::Press).unwrap(),
            b"\x1b[<0;5;3M"
        );
        assert_eq!(
            report(&engine, MouseButton::Left, MouseAction::Release).unwrap(),
            b"\x1b[<0;5;3m"
        );
        assert_eq!(
            report(&engine, MouseButton::WheelUp, MouseAction::Press).unwrap(),
            b"\x1b[<64;5;3M"
        );
        assert_eq!(
            engine.mouse_report(
                MouseButton::Left,
                MouseAction::Press,
                2,
                4,
                MouseModifiers {
                    shift: true,
                    ..MouseModifiers::default()
                },
            ),
            None
        );

        engine.feed(b"\x1b[?1006l\x1b[?1005h");
        let bytes = engine
            .mouse_report(
                MouseButton::Left,
                MouseAction::Press,
                0,
                223,
                MouseModifiers::default(),
            )
            .unwrap();
        assert_eq!(bytes, "\x1b[M \u{100}!".as_bytes());
    }

    #[test]
    fn osc52_writes_reach_clipboard_while_reads_and_invalid_payloads_do_not() {
        let mut engine = TerminalEngine::new(4, 20);
        assert!(
            engine
                .feed(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;p;d29ybGQ=\x1b\\")
                .is_empty()
        );
        assert_eq!(engine.take_clipboard().as_deref(), Some("world"));
        assert!(engine.feed(b"\x1b]52;c;?\x07").is_empty());
        engine.feed(b"\x1b]52;c;\x07\x1b]52;c;not base64!\x07");
        assert_eq!(engine.take_clipboard(), None);
        engine.feed("\x1b]52;c;bGluZSAx4oCUCmxpbmUgMg==\x07".as_bytes());
        assert_eq!(engine.take_clipboard().as_deref(), Some("line 1—\nline 2"));
    }

    #[test]
    fn synchronized_output_is_atomic_and_timeout_flushes_interrupted_frames() {
        let mut engine = TerminalEngine::new(4, 20);
        engine.feed(b"old");
        engine
            .parser
            .advance(&mut engine.term, b"\x1b[?2026h\rnew\x1b[6n");
        let deadline = engine.sync_deadline().unwrap();
        assert!(engine.visible_text().starts_with("old"));
        assert!(
            engine
                .flush_sync_timeout(deadline - std::time::Duration::from_nanos(1))
                .is_empty()
        );
        assert_eq!(engine.flush_sync_timeout(deadline), b"\x1b[1;4R");
        assert!(engine.visible_text().starts_with("new"));
        assert_eq!(engine.sync_deadline(), None);
        engine
            .parser
            .advance(&mut engine.term, b"\x1b[?2026h\rnext\x1b[?2026l");
        assert!(engine.visible_text().starts_with("next"));
    }
}
