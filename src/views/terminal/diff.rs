//! Read-only, aligned Git changes. Parsing is independent of GPUI and happens once per snapshot.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, Bounds, ClipboardItem, Context, EventEmitter, FocusHandle, FontWeight, HighlightStyle,
    IntoElement, KeyDownEvent, MouseButton, Pixels, Render, ScrollHandle, ScrollStrategy,
    SharedString, StyledText, Subscription, Task, UniformListScrollHandle, Window, div, point,
    prelude::*, px, relative, uniform_list,
};
use gpui_component::Theme;

use crate::services::project_git::{DiffContent, DiffKind, ReviewAction, ReviewFile};
use crate::syntax::{self, LineHighlights, LineSource};
use crate::theme::{self, terminal_manager as chrome};
use crate::views::controls::{FocusVisible, hover_label, icon_svg};

const ROW_HEIGHT: f32 = 22.0;
const CONTEXT_LINES: usize = 3;
const MIN_FOLD_LINES: usize = 4;

#[path = "diff_review.rs"]
mod review;
#[path = "diff_words.rs"]
mod words;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    number: usize,
    text: SharedString,
    display: SharedString,
    changed: bool,
    emphasis: Vec<Range<usize>>,
}

impl Line {
    fn new(number: usize, text: &str, changed: bool) -> Self {
        let shared = SharedString::from(text.to_owned());
        let display = if text.contains('\t') {
            SharedString::from(text.replace('\t', "    "))
        } else {
            shared.clone()
        };
        Self {
            number,
            text: shared,
            display,
            changed,
            emphasis: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    before: Option<Line>,
    after: Option<Line>,
}

impl Row {
    fn changed(&self) -> bool {
        self.before.as_ref().is_some_and(|l| l.changed)
            || self.after.as_ref().is_some_and(|l| l.changed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fold {
    rows: Range<usize>,
    expanded: bool,
}

fn folds(rows: &[Row]) -> Vec<Fold> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < rows.len() {
        if rows[i].changed() {
            i += 1;
            continue;
        }
        let start = i;
        while i < rows.len() && !rows[i].changed() {
            i += 1;
        }
        let hs = if start == 0 { 0 } else { start + CONTEXT_LINES };
        let he = if i == rows.len() {
            i
        } else {
            i.saturating_sub(CONTEXT_LINES)
        };
        if he >= hs + MIN_FOLD_LINES {
            out.push(Fold {
                rows: hs..he,
                expanded: false,
            });
        }
    }
    out
}

#[derive(Debug, Default)]
struct Section {
    label: &'static str,
    rows: Vec<Row>,
    additions: usize,
    deletions: usize,
    binary: bool,
    conflicted: bool,
    truncated: bool,
    metadata: Vec<String>,
    code_width: f32,
}

impl Section {
    fn new(label: &'static str) -> Self {
        Self {
            label,
            ..Default::default()
        }
    }
}

fn flush_changes(
    rows: &mut Vec<Row>,
    before: &mut Vec<Line>,
    after: &mut Vec<Line>,
    scratch: &mut words::WordDiffScratch,
) {
    let count = before.len().max(after.len());
    let (mut before, mut after) = (before.drain(..), after.drain(..));
    rows.extend((0..count).map(|_| {
        let (mut old, mut new) = (before.next(), after.next());
        if let (Some(old), Some(new)) = (&mut old, &mut new)
            && let Some(c) = scratch.changes(&old.text, &new.text)
        {
            (old.emphasis, new.emphasis) = (c.before, c.after);
        }
        Row {
            before: old,
            after: new,
        }
    }));
}

fn hunk_start(header: &str) -> Option<(usize, usize)> {
    let mut parts = header.strip_prefix("@@ ")?.split_whitespace();
    let before = parts
        .next()?
        .strip_prefix('-')?
        .split(',')
        .next()?
        .parse()
        .ok()?;
    let after = parts
        .next()?
        .strip_prefix('+')?
        .split(',')
        .next()?
        .parse()
        .ok()?;
    (parts.next()? == "@@").then_some((before, after))
}

fn parse(text: &str) -> Vec<Section> {
    let mut sections = Vec::new();
    let mut section = Section::new("Working tree");
    let (mut old_num, mut new_num, mut in_hunk) = (0, 0, false);
    let (mut before, mut after) = (Vec::new(), Vec::new());
    let mut scratch = words::WordDiffScratch::default();
    for line in text.lines() {
        if matches!(line, "Staged" | "Working tree") {
            flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
            if !section.rows.is_empty()
                || section.conflicted
                || section.binary
                || section.truncated
                || !section.metadata.is_empty()
            {
                sections.push(section);
            }
            section = Section::new(if line == "Staged" {
                "Staged"
            } else {
                "Working tree"
            });
            in_hunk = false;
        } else if line.starts_with("@@@ ") {
            flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
            (section.conflicted, in_hunk) = (true, false);
        } else if let Some((old, new)) = hunk_start(line) {
            flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
            (old_num, new_num, in_hunk) = (old, new, true);
        } else if line.starts_with("Diff truncated:") {
            flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
            (section.truncated, in_hunk) = (true, false);
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            (section.binary, in_hunk) = (true, false);
        } else if line == "\\ No newline at end of file" {
            let note = if !after.is_empty() {
                "After: no newline at end of file"
            } else if !before.is_empty() {
                "Before: no newline at end of file"
            } else {
                "Both versions: no newline at end of file"
            };
            if !section.metadata.iter().any(|s| s == note) {
                section.metadata.push(note.to_owned());
            }
        } else if in_hunk {
            if let Some(t) = line.strip_prefix('-') {
                before.push(Line::new(old_num, t, true));
                old_num += 1;
                section.deletions += 1;
            } else if let Some(t) = line.strip_prefix('+') {
                after.push(Line::new(new_num, t, true));
                new_num += 1;
                section.additions += 1;
            } else if let Some(t) = line
                .strip_prefix(' ')
                .or_else(|| line.is_empty().then_some(""))
            {
                flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
                let shared = Line::new(old_num, t, false);
                let after_line = Line {
                    number: new_num,
                    text: shared.text.clone(),
                    display: shared.display.clone(),
                    changed: false,
                    emphasis: Vec::new(),
                };
                section.rows.push(Row {
                    before: Some(shared),
                    after: Some(after_line),
                });
                old_num += 1;
                new_num += 1;
            } else {
                flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
                in_hunk = false;
            }
        } else if [
            "old mode ",
            "new mode ",
            "rename from ",
            "rename to ",
            "new file mode ",
            "deleted file mode ",
        ]
        .iter()
        .any(|p| line.starts_with(p))
        {
            section.metadata.push(line.into());
        }
    }
    flush_changes(&mut section.rows, &mut before, &mut after, &mut scratch);
    sections.push(section);
    for section in &mut sections {
        let cols = section
            .rows
            .iter()
            .flat_map(|r| r.before.iter().chain(&r.after))
            .map(|l| {
                l.text
                    .chars()
                    .map(|ch| {
                        if ch == '\t' {
                            4
                        } else if ch.is_ascii() {
                            1
                        } else {
                            2
                        }
                    })
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        section.code_width = cols as f32 * 8.4 + 24.0;
    }
    sections
}

struct DiffSyntax {
    before: Option<LineHighlights>,
    after: Option<LineHighlights>,
}

type CachedSpans = Arc<[(Range<usize>, HighlightStyle)]>;

struct CodeSpanCache {
    key: (u64, theme::Appearance),
    entries: HashMap<(usize, bool), CachedSpans>,
}

fn expand_tabs(
    text: &str,
    spans: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if !text.contains('\t') {
        return spans;
    }
    let bytes = text.as_bytes();
    let (mut scanned, mut tabs) = (0usize, 0usize);
    let mut shift = |offset: usize| {
        let offset = offset.min(bytes.len());
        if offset < scanned {
            (scanned, tabs) = (0, 0);
        }
        tabs += bytes[scanned..offset]
            .iter()
            .filter(|&&b| b == b'\t')
            .count();
        scanned = offset;
        offset + tabs * 3
    };
    spans
        .into_iter()
        .map(|(r, style)| {
            let s = shift(r.start);
            (s..shift(r.end).max(s), style)
        })
        .collect()
}

#[derive(Clone)]
pub(super) enum DiffEvent {
    OpenFile,
    Review(ReviewAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayRow {
    Line { source: usize, side: Option<bool> },
    Fold(usize),
}

impl DisplayRow {
    fn source(self) -> Option<usize> {
        match self {
            Self::Line { source, .. } => Some(source),
            Self::Fold(_) => None,
        }
    }
}

fn display_rows(rows: &[Row], folds: &[Fold], split: bool) -> Vec<DisplayRow> {
    let mut out = Vec::new();
    let mut collapsed = folds
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.expanded)
        .peekable();
    let mut i = 0;
    while i < rows.len() {
        if let Some((fold, hidden)) = collapsed.next_if(|(_, f)| f.rows.start == i) {
            out.push(DisplayRow::Fold(fold));
            i = hidden.rows.end;
            continue;
        }
        if split || !rows[i].changed() {
            out.push(DisplayRow::Line {
                source: i,
                side: None,
            });
            i += 1;
            continue;
        }
        let start = i;
        while i < rows.len() && rows[i].changed() {
            i += 1;
        }
        for right in [false, true] {
            for (source, row) in rows.iter().enumerate().take(i).skip(start) {
                if if right {
                    row.after.is_some()
                } else {
                    row.before.is_some()
                } {
                    out.push(DisplayRow::Line {
                        source,
                        side: Some(right),
                    });
                }
            }
        }
    }
    out
}

#[derive(Default)]
struct DiffUiState {
    active: usize,
    split: bool,
    operation_busy: bool,
    hunk_cursor: Option<usize>,
    files_expanded: bool,
    body_expanded: bool,
    parent_picker: bool,
    parent_trigger_bounds: Option<Bounds<Pixels>>,
    copied_hash: bool,
    copy_generation: u64,
    syntax_generation: u64,
    syntax_version: u64,
}

pub(super) struct DiffView {
    workspace: PathBuf,
    pub(super) file: ReviewFile,
    sections: Vec<Section>,
    folds: Vec<Fold>,
    content: DiffContent,
    display: Vec<DisplayRow>,
    hunk_rows: Vec<usize>,
    hunk_display: Vec<usize>,
    pub(super) focus: FocusHandle,
    _focus_subscription: Subscription,
    scroll: UniformListScrollHandle,
    code_scroll: ScrollHandle,
    files_scroll: UniformListScrollHandle,
    selection: Option<(bool, usize, usize)>,
    ui: DiffUiState,
    syntax: Option<DiffSyntax>,
    code_spans: RefCell<CodeSpanCache>,
    _syntax_task: Option<Task<()>>,
}

impl DiffView {
    pub(super) fn new(
        workspace: PathBuf,
        file: ReviewFile,
        content: DiffContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let _focus_subscription = cx.on_focus_out(&focus, window, |v, _, _, cx| {
            let changed =
                v.selection.take().is_some() | std::mem::replace(&mut v.ui.parent_picker, false);
            if changed {
                cx.notify();
            }
        });
        let mut view = Self {
            workspace,
            file: file.clone(),
            sections: parse(""),
            folds: Vec::new(),
            content: DiffContent::Loading,
            display: Vec::new(),
            hunk_rows: Vec::new(),
            hunk_display: Vec::new(),
            focus,
            _focus_subscription,
            scroll: UniformListScrollHandle::new(),
            code_scroll: ScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
            selection: None,
            ui: DiffUiState::default(),
            syntax: None,
            code_spans: RefCell::new(CodeSpanCache {
                key: (0, theme::appearance()),
                entries: HashMap::new(),
            }),
            _syntax_task: None,
        };
        view.update_snapshot(file, content, cx);
        view
    }

    pub(super) fn update_snapshot(
        &mut self,
        file: ReviewFile,
        content: DiffContent,
        cx: &mut Context<Self>,
    ) {
        let same_commit = self
            .file
            .commit
            .as_ref()
            .map(|c| (&c.summary.id, &c.parent))
            == file.commit.as_ref().map(|c| (&c.summary.id, &c.parent));
        let same_file = self.file.path == file.path && self.file.kind == file.kind && same_commit;
        if !same_commit {
            self.ui.files_expanded = false;
            self.ui.body_expanded = false;
            self.ui.parent_picker = false;
            self.ui.copied_hash = false;
            self.files_scroll = UniformListScrollHandle::new();
        }
        if file.total > 0 {
            self.files_scroll
                .scroll_to_item(file.position, ScrollStrategy::Center);
        }
        self.file = file;
        if same_file && self.content == content {
            cx.notify();
            return;
        }
        let prev_raw = match &self.content {
            DiffContent::Ready(t) => t.as_str(),
            _ => "",
        };
        let next_raw = match &content {
            DiffContent::Ready(t) => t.as_str(),
            _ => "",
        };
        if (!same_file || prev_raw != next_raw) && !matches!(content, DiffContent::Loading) {
            self.selection = None;
            self.ui.hunk_cursor = None;
            self.scroll = UniformListScrollHandle::new();
            self.code_scroll.set_offset(point(px(0.0), px(0.0)));
        }
        self.sections = parse(next_raw);
        self.ui.active = self.sections.len().saturating_sub(1);
        self.folds = folds(&self.sections[self.ui.active].rows);
        self.rebuild_display();
        self.start_syntax(cx);
        self.content = content;
        cx.notify();
    }

    fn start_syntax(&mut self, cx: &mut Context<Self>) {
        self.syntax = None;
        self._syntax_task = None;
        self.ui.syntax_generation = self.ui.syntax_generation.wrapping_add(1);
        self.ui.syntax_version = self.ui.syntax_version.wrapping_add(1);
        let gen_id = self.ui.syntax_generation;
        let Some(language) = syntax::language_for_path(&self.file.path) else {
            return;
        };
        let rows = &self.sections[self.ui.active].rows;
        if rows.is_empty() {
            return;
        }
        let before_lines: Vec<Option<SharedString>> = rows
            .iter()
            .map(|r| r.before.as_ref().map(|l| l.text.clone()))
            .collect();
        let after_lines: Vec<Option<SharedString>> = rows
            .iter()
            .map(|r| r.after.as_ref().map(|l| l.text.clone()))
            .collect();
        let (has_before, has_after) = (
            before_lines.iter().any(Option::is_some),
            after_lines.iter().any(Option::is_some),
        );
        let work = cx.background_executor().spawn(async move {
            let build = |has: bool, lines: &[Option<SharedString>]| {
                has.then(|| {
                    LineSource::new(lines.iter().map(|l| l.as_ref().map(AsRef::as_ref)))
                        .highlight(language)
                })
            };
            DiffSyntax {
                before: build(has_before, &before_lines),
                after: build(has_after, &after_lines),
            }
        });
        self._syntax_task = Some(cx.spawn(async move |view, cx| {
            let parsed = work.await;
            let _ = view.update(cx, |v, cx| {
                if v.ui.syntax_generation != gen_id {
                    return;
                }
                v.syntax = Some(parsed);
                v.ui.syntax_version = v.ui.syntax_version.wrapping_add(1);
                cx.notify();
            });
        }));
    }

    /// Cached per-row combined syntax + word-emphasis highlights, keyed by
    /// `(syntax_version, theme::appearance())` with bounded window eviction.
    fn code_text(
        &self,
        index: usize,
        right: bool,
        line: Option<&Line>,
        cx: &App,
    ) -> gpui::AnyElement {
        let Some(line) = line else {
            return SharedString::new_static("").into_any_element();
        };
        let spans = {
            let mut cache = self.code_spans.borrow_mut();
            let key = (self.ui.syntax_version, theme::appearance());
            if cache.key != key {
                cache.entries.clear();
                cache.key = key;
            } else if cache.entries.len() > 256 {
                let (lo, hi) = (index.saturating_sub(96), index + 96);
                cache.entries.retain(|&(row, _), _| row >= lo && row <= hi);
            }
            cache
                .entries
                .entry((index, right))
                .or_insert_with(|| {
                    let syntax = match (&self.syntax, cx.try_global::<Theme>()) {
                        (Some(s), Some(t)) => if right {
                            s.after.as_ref()
                        } else {
                            s.before.as_ref()
                        }
                        .map_or_else(Vec::new, |side| {
                            expand_tabs(&line.text, side.styles(index, &t.highlight_theme))
                        }),
                        _ => Vec::new(),
                    };
                    let emphasis = if line.emphasis.is_empty() {
                        Vec::new()
                    } else {
                        let fill = HighlightStyle {
                            background_color: Some(
                                if right {
                                    theme::diff_added_emphasis()
                                } else {
                                    theme::diff_removed_emphasis()
                                }
                                .into(),
                            ),
                            ..Default::default()
                        };
                        expand_tabs(
                            &line.text,
                            line.emphasis.iter().map(|r| (r.clone(), fill)).collect(),
                        )
                    };
                    Arc::from(gpui::combine_highlights(syntax, emphasis).collect::<Vec<_>>())
                })
                .clone()
        };
        if spans.is_empty() {
            line.display.clone().into_any_element()
        } else {
            StyledText::new(line.display.clone())
                .with_highlights(spans.iter().cloned())
                .into_any_element()
        }
    }

    fn set_split(&mut self, split: bool, cx: &mut Context<Self>) {
        if self.ui.split == split {
            return;
        }
        let top = (-f32::from(self.scroll.0.borrow().base_handle.offset().y) / ROW_HEIGHT).max(0.0)
            as usize;
        let source = self.display.get(top).and_then(|row| match row {
            DisplayRow::Line { source, .. } => Some(*source),
            DisplayRow::Fold(f) => self.folds.get(*f).map(|f| f.rows.start),
        });
        self.ui.split = split;
        self.code_scroll.set_offset(point(px(0.0), px(0.0)));
        self.rebuild_display();
        if let Some(src) = source
            && let Some(idx) = self.display.iter().position(|r| r.source() == Some(src))
        {
            self.scroll.scroll_to_item_strict(idx, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn rebuild_display(&mut self) {
        let rows = &self.sections[self.ui.active].rows;
        self.display = display_rows(rows, &self.folds, self.ui.split);
        self.hunk_rows = (0..rows.len())
            .filter(|&i| rows[i].changed() && (i == 0 || !rows[i - 1].changed()))
            .collect();
        self.hunk_display.clear();
        for (i, row) in self.display.iter().enumerate() {
            if self.hunk_rows.get(self.hunk_display.len()) == row.source().as_ref() {
                self.hunk_display.push(i);
            }
        }
    }

    fn expand_fold(&mut self, fold: usize, cx: &mut Context<Self>) {
        if let Some(f) = self.folds.get_mut(fold) {
            f.expanded = true;
            self.rebuild_display();
            cx.notify();
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let text = match self.selection {
            Some((right, anchor, end)) => self.sections[self.ui.active].rows
                [anchor.min(end)..=anchor.max(end)]
                .iter()
                .filter_map(|r| {
                    if right {
                        r.after.as_ref()
                    } else {
                        r.before.as_ref()
                    }
                    .map(|l| l.text.as_ref())
                })
                .collect::<Vec<_>>()
                .join("\n"),
            None => match &self.content {
                DiffContent::Ready(t) => t.clone(),
                _ => String::new(),
            },
        };
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if m.platform {
            return;
        }
        match (m.control, m.alt, m.shift, key) {
            (true, false, false, "c") => self.copy(cx),
            (true, false, false, "o") if self.file.commit.is_none() => cx.emit(DiffEvent::OpenFile),
            (false, true, _, "up") => cx.emit(DiffEvent::Review(ReviewAction::Navigate(-1))),
            (false, true, _, "down") => cx.emit(DiffEvent::Review(ReviewAction::Navigate(1))),
            (false, true, _, "u") => self.set_split(false, cx),
            (false, true, _, "s") => self.set_split(true, cx),
            (_, _, shift, "f7") => self.navigate_hunk(!shift, cx),
            (_, _, _, "f5") => cx.emit(DiffEvent::Review(ReviewAction::Navigate(0))),
            (true, false, true, "left" | "right") => {
                let x = (self.code_scroll.offset().x
                    + px(if key == "left" { 120.0 } else { -120.0 }))
                .clamp(-self.code_scroll.max_offset().width, px(0.0));
                self.code_scroll.set_offset(point(x, px(0.0)));
            }
            (_, _, _, "escape") => {
                if self.ui.parent_picker {
                    self.ui.parent_picker = false;
                    window.focus(&self.focus);
                } else {
                    self.selection = None;
                }
            }
            (false, false, shift, "up" | "down" | "home" | "end" | "left" | "right") => {
                let rows = &self.sections[self.ui.active].rows;
                if rows.is_empty() {
                    return;
                }
                let (mut right, anchor, mut end) = self.selection.unwrap_or((true, 0, 0));
                match key {
                    "up" => end = end.saturating_sub(1),
                    "down" => end = (end + 1).min(rows.len() - 1),
                    "home" => end = 0,
                    "end" => end = rows.len() - 1,
                    "left" => right = false,
                    "right" => right = true,
                    _ => {}
                }
                if !self.ui.split && !shift {
                    let row = &rows[end];
                    right = !row.changed()
                        || (right && row.after.is_some())
                        || (!right && row.before.is_none());
                }
                self.selection = Some((right, if shift { anchor } else { end }, end));
                if let Some(f) = self
                    .folds
                    .iter()
                    .position(|f| !f.expanded && f.rows.contains(&end))
                {
                    self.folds[f].expanded = true;
                    self.rebuild_display();
                }
                let target = self
                    .display
                    .iter()
                    .position(|r| matches!(r, DisplayRow::Line { source, side } if *source == end && side.is_none_or(|s| s == right)))
                    .unwrap_or(0);
                self.scroll.scroll_to_item(target, ScrollStrategy::Center);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn cell(
        &self,
        before: Option<&Line>,
        after: Option<&Line>,
        right: bool,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let line = if right { after } else { before };
        let selected = self
            .selection
            .is_some_and(|(s, a, e)| s == right && (a.min(e)..=a.max(e)).contains(&index));
        let changed = line.is_some_and(|l| l.changed);
        let bg = if selected {
            theme::selection()
        } else if changed {
            if right {
                theme::diff_added()
            } else {
                theme::diff_removed()
            }
        } else if line.is_none() {
            theme::diff_empty()
        } else {
            theme::canvas()
        };
        let gutter = |l: Option<&Line>| {
            div()
                .w(px(44.0))
                .flex_shrink_0()
                .pr(px(12.0))
                .text_right()
                .text_color(if changed { theme::bone() } else { theme::ash() })
                .child(l.map_or_else(String::new, |l| l.number.to_string()))
        };
        let mut code = div()
            .id((
                if right {
                    "diff-code-after"
                } else {
                    "diff-code-before"
                },
                index,
            ))
            .debug_selector(move || format!("diff-code-{index}-{right}"))
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.code_scroll)
            .child(
                div()
                    .debug_selector(move || format!("diff-text-{index}-{right}"))
                    .w(px(self.sections[self.ui.active].code_width))
                    .pl(px(8.0))
                    .whitespace_nowrap()
                    .child(self.code_text(index, right, line, cx)),
            );
        code.style().restrict_scroll_to_axis = Some(true);

        div()
            .id((if right { "diff-after" } else { "diff-before" }, index))
            .debug_selector(move || format!("diff-{index}-{right}"))
            .h(px(ROW_HEIGHT))
            .when(self.ui.split, |c| c.w(relative(0.5)).flex_shrink_0())
            .when(!self.ui.split, |c| c.w_full())
            .min_w_0()
            .flex()
            .items_center()
            .bg(bg)
            .text_color(theme::bone())
            .when(self.ui.split && right, |c| {
                c.border_l_1().border_color(theme::edge_soft())
            })
            .cursor(gpui::CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, ev: &gpui::MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    v.ui.parent_picker = false;
                    w.focus(&v.focus);
                    let anchor = if ev.modifiers.shift {
                        v.selection
                            .filter(|(s, _, _)| *s == right)
                            .map_or(index, |(_, a, _)| a)
                    } else {
                        index
                    };
                    v.selection = Some((right, anchor, index));
                    cx.notify();
                }),
            )
            .when(!self.ui.split, |c| {
                c.child(div().w(px(4.0)).flex_shrink_0())
                    .child(gutter(before))
            })
            .child(gutter(if self.ui.split { line } else { after }))
            .child(
                div()
                    .w(px(16.0))
                    .flex_shrink_0()
                    .text_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if selected {
                        theme::bone()
                    } else if right {
                        theme::success()
                    } else {
                        theme::error()
                    })
                    .children(changed.then_some(if right { "+" } else { "−" })),
            )
            .child(code)
            .into_any_element()
    }

    pub(super) fn set_operation_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.ui.operation_busy != busy {
            self.ui.operation_busy = busy;
            cx.notify();
        }
    }

    fn navigate_hunk(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.hunk_rows.is_empty() {
            return;
        }
        let n = self.hunk_rows.len();
        let idx = match self.ui.hunk_cursor {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None if forward => 0,
            None => n - 1,
        };
        self.ui.hunk_cursor = Some(idx);
        let src = self.hunk_rows[idx];
        self.selection = Some((
            self.sections[self.ui.active].rows[src].after.is_some(),
            src,
            src,
        ));
        self.scroll
            .scroll_to_item_strict(self.hunk_display[idx], ScrollStrategy::Top);
        cx.notify();
    }

    fn can_discard(&self) -> bool {
        !self.ui.operation_busy
            && self.file.commit.is_none()
            && self.file.total > 0
            && self.file.kind == DiffKind::WorkingTree
            && self.file.marker != "!"
            && matches!(self.content, DiffContent::Ready(_))
    }

    fn fold_row(&self, fold: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let count = self.folds[fold].rows.len();
        div()
            .id(("diff-fold", fold))
            .group("diff-fold")
            .debug_selector(move || format!("diff-fold-{fold}"))
            .h(px(ROW_HEIGHT))
            .w_full()
            .pl(px(if self.ui.split { 16.0 } else { 60.0 }))
            .flex()
            .items_center()
            .gap(px(8.0))
            .bg(theme::chrome())
            .border_y_1()
            .border_color(theme::edge_soft())
            .font_family(chrome::CHROME_FONT)
            .text_size(px(11.0))
            .text_color(theme::ash())
            .tab_index(0)
            .cursor_pointer()
            .hover(|s| s.bg(theme::panel_hover()))
            .focus_visible(|s| s.border_color(theme::focus()))
            .child(
                icon_svg("icons/chevron-down.svg", 12.0, theme::ash())
                    .group_hover("diff-fold", |s| s.text_color(theme::bone())),
            )
            .child(hover_label(
                "diff-fold",
                format!(
                    "Show {count} unchanged line{}",
                    if count == 1 { "" } else { "s" }
                ),
            ))
            .on_click(cx.listener(move |v, _, _, cx| v.expand_fold(fold, cx)))
            .into_any_element()
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (source, side) = match self.display[index] {
            DisplayRow::Fold(fold) => return self.fold_row(fold, cx),
            DisplayRow::Line { source, side } => (source, side),
        };
        let Row { before, after } = &self.sections[self.ui.active].rows[source];
        if self.ui.split {
            return div()
                .h(px(ROW_HEIGHT))
                .w_full()
                .flex()
                .child(self.cell(before.as_ref(), None, false, source, cx))
                .child(self.cell(None, after.as_ref(), true, source, cx))
                .into_any_element();
        }
        let (b, a, right) = match side {
            Some(false) => (before.as_ref(), None, false),
            Some(true) => (None, after.as_ref(), true),
            None => (before.as_ref(), after.as_ref(), true),
        };
        self.cell(b, a, right, source, cx)
    }
}

impl EventEmitter<DiffEvent> for DiffView {}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_review(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_view_keeps_deletions_before_additions_and_context_once() {
        let s = parse("@@ -1,3 +1,3 @@\n-old one\n-old two\n+new one\n+new two\n context\n");
        let sides: Vec<_> = display_rows(&s[0].rows, &[], false)
            .iter()
            .map(|r| match r {
                DisplayRow::Line { side, .. } => *side,
                DisplayRow::Fold(_) => unreachable!(),
            })
            .collect();
        assert_eq!(
            sides,
            vec![Some(false), Some(false), Some(true), Some(true), None]
        );
        assert_eq!(display_rows(&s[0].rows, &[], true).len(), 3);
    }

    #[test]
    fn long_unchanged_runs_fold_around_changes_and_expand_in_place() {
        let mut diff = "@@ -1,41 +1,41 @@\n".to_owned();
        for i in 0..20 {
            diff.push_str(&format!(" before {i}\n"));
        }
        diff.push_str("-old\n+new\n");
        for i in 0..20 {
            diff.push_str(&format!(" after {i}\n"));
        }
        let rows = &parse(&diff)[0].rows;
        let mut folds = folds(rows);
        assert_eq!(
            folds.iter().map(|f| f.rows.clone()).collect::<Vec<_>>(),
            vec![0..17, 24..41]
        );
        let collapsed = display_rows(rows, &folds, true);
        assert_eq!(
            (collapsed.len(), collapsed[0], collapsed[8]),
            (9, DisplayRow::Fold(0), DisplayRow::Fold(1))
        );
        folds[0].expanded = true;
        let expanded = display_rows(rows, &folds, true);
        assert_eq!((expanded.len(), expanded[0].source()), (25, Some(0)));
        assert_eq!(super::folds(&rows[..24]).len(), 1);
    }

    #[test]
    fn combined_conflicts_and_newline_only_changes_remain_explicit() {
        let s = parse("Working tree\n@@@ -1,1 -1,1 +1,5 @@@\n++<<<<<<< HEAD\n");
        assert!(s[0].conflicted && s[0].rows.is_empty());
        assert_eq!(
            parse("@@ -1 +1 @@\n-same\n\\ No newline at end of file\n+same\n")[0].metadata,
            ["Before: no newline at end of file"]
        );
        assert_eq!(
            parse("@@ -1 +1 @@\n-same\n+same\n\\ No newline at end of file\n")[0].metadata,
            ["After: no newline at end of file"]
        );
    }

    #[test]
    fn horizontal_extent_reserves_space_for_wide_unicode() {
        assert!(
            parse(&format!("@@ -0,0 +1 @@\n+{}\n", "界".repeat(80)))[0].code_width
                >= 80.0 * 2.0 * 7.2
        );
    }

    #[test]
    fn replacements_align_and_preserve_context_line_numbers() {
        let s = &parse(
            "Working tree\n\ndiff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -42,4 +42,5 @@ function\n context\n-old\n+new\n+extra\n tail\n",
        )[0];
        assert_eq!((s.additions, s.deletions, s.rows.len()), (2, 1, 4));
        assert!(
            matches!(&s.rows[1], Row { before: Some(b), after: Some(a) } if b.number == 43 && b.text == "old" && a.number == 43 && a.text == "new")
        );
        assert!(
            matches!(&s.rows[2], Row { before: None, after: Some(a) } if a.number == 44 && a.text == "extra")
        );
        assert!(
            matches!(&s.rows[3], Row { before: Some(b), after: Some(a) } if b.number == 44 && a.number == 45 && !b.changed)
        );
    }

    #[test]
    fn paired_replacements_carry_word_emphasis_and_rewrites_do_not() {
        let rows = &parse("@@ -1,3 +1,3 @@\n-let total = count(1);\n-fn parse(input: &str)\n-removed only\n+let total = count(2);\n+struct Cache { entries: Vec<u8> }\n context\n")[0].rows;
        let (Some(o0), Some(n0)) = (&rows[0].before, &rows[0].after) else {
            panic!()
        };
        assert_eq!(
            (
                &o0.text[o0.emphasis[0].clone()],
                &n0.text[n0.emphasis[0].clone()]
            ),
            ("1", "2")
        );
        let (Some(o1), Some(n1)) = (&rows[1].before, &rows[1].after) else {
            panic!()
        };
        assert!(o1.emphasis.is_empty() && n1.emphasis.is_empty());
        assert!(
            rows[2].before.as_ref().unwrap().emphasis.is_empty()
                && rows[3].before.as_ref().unwrap().emphasis.is_empty()
        );
    }

    #[test]
    fn staged_and_worktree_sections_remain_distinct() {
        let s = parse(
            "Staged\n\n@@ -0,0 +1 @@\n+first\n\\ No newline at end of file\n\nWorking tree\n\n@@ -1 +1 @@\n-first\n+second\n",
        );
        assert_eq!(s.len(), 2);
        assert_eq!(
            (s[0].label, s[0].additions, s[0].deletions),
            ("Staged", 1, 0)
        );
        assert_eq!(
            (s[1].label, s[1].additions, s[1].deletions),
            ("Working tree", 1, 1)
        );
    }

    #[test]
    fn file_headers_binary_metadata_and_truncation_are_not_code() {
        let s = parse(
            "Working tree\n\n--- a/image\n+++ b/image\nBinary files a/image and b/image differ\n\nDiff truncated: use Git in a terminal to inspect the full change.\n",
        );
        assert!(s[0].binary && s[0].truncated && s[0].rows.is_empty() && s[0].additions == 0);
        assert_eq!(
            parse("Working tree\nold mode 100644\nnew mode 100755\n")[0]
                .metadata
                .len(),
            2
        );
    }

    #[test]
    fn multiple_hunks_flush_uneven_deletions_and_keep_unicode() {
        let s = parse("@@ -1,2 +0,0 @@\n-α\n-β\n@@ -10 +8 @@\n café\n");
        assert_eq!(s[0].rows.len(), 3);
        assert!(
            matches!(&s[0].rows[1], Row { before: Some(l), after: None } if l.number == 2 && l.text == "β")
        );
        assert!(
            matches!(&s[0].rows[2], Row { before: Some(b), after: Some(a) } if b.number == 10 && a.number == 8 && a.text == "café")
        );
        assert_eq!(
            (hunk_start("@@ invalid @@"), parse("")[0].rows.len()),
            (None, 0)
        );
    }

    #[test]
    fn tabs_shift_highlight_ranges_to_the_widened_display_text() {
        let style = HighlightStyle {
            color: Some(gpui::red()),
            ..Default::default()
        };
        let text = "\tfn\t(x)";
        let spans = expand_tabs(text, vec![(1..3, style), (4..7, style)]);
        let display = text.replace('\t', "    ");
        assert_eq!(
            (&display[spans[0].0.clone()], &display[spans[1].0.clone()]),
            ("fn", "(x)")
        );
        assert_eq!(
            (
                expand_tabs("plain", vec![(0..5, style)])[0].0.clone(),
                expand_tabs(text, vec![(4..7, style), (1..3, style)]).len()
            ),
            (0..5, 2)
        );
    }

    #[gpui::test]
    async fn diff_view_escape_closes_parent_picker_before_clearing_selection_and_blur_clears_both(
        cx: &mut gpui::TestAppContext,
    ) {
        struct Host {
            diff: gpui::Entity<DiffView>,
            other: FocusHandle,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .child(self.diff.clone())
                    .child(div().id("other-pane").track_focus(&self.other).size_4())
            }
        }

        let dir = crate::services::test_support::TestDir::new("diff-view-ux");
        cx.update(gpui_component::init);
        let root = dir.0.clone();
        let file = ReviewFile {
            path: root.join("demo.rs"),
            kind: DiffKind::WorkingTree,
            position: 0,
            total: 1,
            marker: "M",
            commit: None,
        };
        let content = DiffContent::Ready("@@ -1 +1 @@\n-old\n+new\n".into());
        let (host, vcx) = cx.add_window_view(move |w, cx| Host {
            diff: cx.new(|cx| DiffView::new(root, file, content, w, cx)),
            other: cx.focus_handle(),
        });
        let view = vcx.read_entity(&host, |h, _| h.diff.clone());
        let other = vcx.read_entity(&host, |h, _| h.other.clone());

        vcx.update(|w, cx| {
            w.activate_window();
            cx.activate(true);
        });
        vcx.update_window_entity(&view, |v, w, cx| {
            v.selection = Some((true, 0, 0));
            v.ui.parent_picker = true;
            w.focus(&v.focus);
            cx.notify();
        });
        vcx.run_until_parked();

        // Verify DiffView is reachable via Tab focus traversal.
        vcx.update(|w, _| w.blur());
        vcx.run_until_parked();
        vcx.update(|w, _| w.focus_next());
        vcx.update_window_entity(&view, |v, w, _| {
            assert!(v.focus.is_focused(w));
        });

        // Re-set selection + parent picker for Escape check.
        vcx.update_window_entity(&view, |v, w, cx| {
            v.selection = Some((true, 0, 0));
            v.ui.parent_picker = true;
            w.focus(&v.focus);
            cx.notify();
        });
        vcx.run_until_parked();

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, _| {
            assert!(!v.ui.parent_picker);
            assert!(v.selection.is_some());
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, _| {
            assert!(v.selection.is_none());
        });

        // Re-set both, then move focus to another pane.
        vcx.update_window_entity(&view, |v, w, cx| {
            v.selection = Some((true, 0, 0));
            v.ui.parent_picker = true;
            w.focus(&v.focus);
            cx.notify();
        });
        vcx.simulate_keystrokes("f9");
        vcx.update(|w, _| w.focus(&other));
        vcx.simulate_keystrokes("f9");
        vcx.read_entity(&view, |v, _| {
            assert!(v.selection.is_none());
            assert!(!v.ui.parent_picker);
        });
    }
}
