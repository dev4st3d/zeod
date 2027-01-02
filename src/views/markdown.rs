//! Render GitHub-flavored Markdown using GPUI text runs, syntax highlighting,
//! inline code pills, callout alerts, and precision interactive tables.
//! Remote images and raw HTML stay inert.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ::markdown::{
    ParseOptions,
    mdast::{AlignKind, Node},
    to_mdast,
};
use gpui::{
    AnyElement, App, BorderStyle, Bounds, Context, Div, Element, ElementId, FontStyle, FontWeight,
    GlobalElementId, InspectorElementId, InteractiveText, IntoElement, LayoutId, Pixels, Rgba,
    SharedString, StyledText, TextLayout, TextRun, UnderlineStyle, Window, div, font, point,
    prelude::*, px, quad, size,
};
use gpui_component::highlighter::HighlightTheme;
use url::Url;

use crate::services::terminal_font::{AgentFont, TerminalFont};
use crate::syntax::{self, DocumentHighlights};
use crate::theme::{self, Appearance, terminal_manager as chrome};
use crate::views::agy::state::{CopyTarget, TableSort, TableSortDir};
use crate::views::controls::{FocusVisible, icon_svg, text_tooltip};

const BODY_FONT: &str = chrome::CHROME_FONT;

fn scaled(el: Div, font: &TerminalFont, size: f32, height: f32) -> Div {
    let scale = font.size / AgentFont::defaults().size;
    let size = size * scale;
    let height = height * scale * font.line_height / AgentFont::defaults().line_height;
    el.text_size(px(size)).line_height(px(height.max(size)))
}
const THOUGHT_SIZE: f32 = 12.5;
const THOUGHT_LINE_HEIGHT: f32 = 19.5;
const STREAM_TABLE_FIT_PX: f32 = 796.0;
const CODE_CACHE_CAPACITY: usize = 64;

pub(crate) enum MarkdownLinkAction {
    OpenUrl(String),
    OpenWorkspaceFile(PathBuf),
}

pub(crate) fn resolve_markdown_link(
    workspace: &Path,
    destination: &str,
) -> Result<MarkdownLinkAction, &'static str> {
    let url = Url::parse(destination).or_else(|_| {
        Url::from_directory_path(workspace)
            .map_err(|_| ())?
            .join(destination)
            .map_err(|_| ())
    });
    match url {
        Ok(url) if matches!(url.scheme(), "https" | "http") => {
            Ok(MarkdownLinkAction::OpenUrl(url.into()))
        }
        Ok(url) if url.scheme() == "file" && url.host().is_none() => {
            if let Ok(path) = url.to_file_path()
                && path.starts_with(workspace)
            {
                Ok(MarkdownLinkAction::OpenWorkspaceFile(path))
            } else {
                Err("Open a file inside this workspace.")
            }
        }
        _ => Err("This link cannot be opened here."),
    }
}

pub(crate) trait MarkdownHost: 'static + Sized {
    fn id_prefix(&self) -> &'static str;
    fn active_copy(&self) -> Option<&CopyTarget>;
    fn table_sort(&self, turn_id: u64, offset: usize) -> Option<TableSort>;
    fn copy_text(&mut self, target: CopyTarget, text: String, cx: &mut Context<Self>);
    fn cycle_table_sort(&mut self, turn_id: u64, offset: usize, col: usize, cx: &mut Context<Self>);
    fn reset_table_sort(&mut self, turn_id: u64, offset: usize, cx: &mut Context<Self>);
    fn open_markdown_link(&mut self, destination: &str, cx: &mut Context<Self>);

    #[cfg(test)]
    fn record_markdown_layout(
        &self,
        _cx: &App,
        _turn_id: u64,
        _offset: usize,
        _styled: &StyledText,
    ) {
    }
}

fn md_id(prefix: &'static str, suffix: &'static str, num: u64) -> ElementId {
    ElementId::Name(format!("{prefix}-{suffix}-{num}").into())
}

fn column() -> Div {
    div().w_full().min_w_0().flex_shrink_0().flex().flex_col()
}

// Stretch the text itself to the column. An auto-sized row can measure unwrapped
// text at its intrinsic width, even when the outer bubble has a maximum width.
pub(crate) fn prose(cx: &App) -> Div {
    let font = AgentFont::global(cx);
    div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .whitespace_normal()
        .font_family(font.family.clone())
        .text_size(px(font.size))
        .line_height(px(font.line_height_px()))
        .text_color(theme::bone())
}

pub(crate) fn render_markdown<H: MarkdownHost>(
    turn_id: u64,
    markdown: &str,
    host: &H,
    cx: &mut Context<H>,
) -> Vec<AnyElement> {
    let Ok(Node::Root(root)) = to_mdast(markdown, &ParseOptions::gfm()) else {
        return vec![prose(cx).child(markdown.to_owned()).into_any_element()];
    };
    let mut renderer = Renderer {
        turn_id,
        host,
        cx,
        thought_mode: false,
    };
    renderer.blocks(&root.children, 0, false)
}

/// Render reasoning / thinking text with full GFM Markdown support in the same
/// typographic ink family (`theme::ash()`) as the assistant response below.
pub(crate) fn render_thought_markdown<H: MarkdownHost>(
    turn_id: u64,
    markdown: &str,
    host: &H,
    cx: &mut Context<H>,
) -> Div {
    let prefix = host.id_prefix();
    let body = match to_mdast(markdown, &ParseOptions::gfm()) {
        Ok(Node::Root(root)) => {
            let mut renderer = Renderer {
                turn_id,
                host,
                cx,
                thought_mode: true,
            };
            renderer.blocks(&root.children, 0, true)
        }
        _ => vec![
            scaled(
                prose(cx),
                AgentFont::global(cx),
                THOUGHT_SIZE,
                THOUGHT_LINE_HEIGHT,
            )
            .text_color(theme::ash())
            .child(markdown.to_owned())
            .into_any_element(),
        ],
    };
    column()
        .debug_selector(move || format!("{prefix}-thought-{turn_id}"))
        .children(body)
}

#[derive(Clone, Copy)]
enum BlockKind {
    Heading(u8),
    Paragraph,
    List,
    Quote,
    Code,
    Table,
    Rule,
    Other,
}

impl BlockKind {
    fn of(node: &Node) -> Self {
        match node {
            Node::Heading(h) => Self::Heading(h.depth),
            Node::Paragraph(_) => Self::Paragraph,
            Node::List(_) => Self::List,
            Node::Blockquote(_) => Self::Quote,
            Node::Code(_) => Self::Code,
            Node::Table(_) => Self::Table,
            Node::ThematicBreak(_) => Self::Rule,
            _ => Self::Other,
        }
    }
}

fn block_top_gap(prev: BlockKind, curr: BlockKind, depth: usize, thought: bool) -> f32 {
    if thought {
        return match (prev, curr) {
            (BlockKind::Heading(_), _) => 4.0,
            (_, BlockKind::Heading(_)) => 8.0,
            _ => 6.0,
        };
    }
    if depth > 0 {
        return match (prev, curr) {
            (_, BlockKind::Code | BlockKind::Table | BlockKind::Quote) => 8.0,
            (BlockKind::Code | BlockKind::Table | BlockKind::Quote, _) => 8.0,
            _ => 5.0,
        };
    }
    match (prev, curr) {
        (_, BlockKind::Heading(1)) => 18.0,
        (_, BlockKind::Heading(2)) => 16.0,
        (_, BlockKind::Heading(3)) => 13.0,
        (_, BlockKind::Heading(_)) => 10.0,
        (BlockKind::Heading(_), _) => 6.0,
        (_, BlockKind::Table | BlockKind::Code) => 12.0,
        (BlockKind::Table | BlockKind::Code, _) => 12.0,
        (_, BlockKind::Rule) | (BlockKind::Rule, _) => 12.0,
        (BlockKind::Paragraph, BlockKind::List) => 6.0,
        (_, BlockKind::Quote) | (BlockKind::Quote, _) => 10.0,
        _ => 10.0,
    }
}

struct Renderer<'a, 'b, H: MarkdownHost> {
    turn_id: u64,
    host: &'a H,
    cx: &'a mut Context<'b, H>,
    thought_mode: bool,
}

impl<H: MarkdownHost> Renderer<'_, '_, H> {
    fn base_prose(&self, muted: bool) -> Div {
        let mut el = prose(self.cx);
        if self.thought_mode {
            el = scaled(
                el,
                AgentFont::global(self.cx),
                THOUGHT_SIZE,
                THOUGHT_LINE_HEIGHT,
            )
            .text_color(theme::ash());
        } else if muted {
            el = el.text_color(theme::ash());
        }
        el
    }

    fn blocks(&mut self, nodes: &[Node], depth: usize, muted: bool) -> Vec<AnyElement> {
        let mut out = Vec::with_capacity(nodes.len());
        let mut prev_kind: Option<BlockKind> = None;

        for (i, node) in nodes.iter().enumerate() {
            if matches!(node, Node::Definition(_)) {
                continue;
            }
            let curr_kind = BlockKind::of(node);
            let top_gap = prev_kind
                .map(|prev| block_top_gap(prev, curr_kind, depth, self.thought_mode))
                .unwrap_or(0.0);
            let offset = node.position().map_or(i, |p| p.start.offset);
            let element =
                match node {
                    Node::Paragraph(p) => {
                        let lead_title = !muted
                            && !self.thought_mode
                            && depth == 0
                            && matches!(p.children.as_slice(), [Node::Strong(_)]);
                        let text = self.inline(&p.children, offset, lead_title, muted, false);
                        let mut el = self.base_prose(muted);
                        if !self.thought_mode {
                            let prefix = self.host.id_prefix();
                            let turn_id = self.turn_id;
                            el = el.debug_selector(move || {
                                format!("{prefix}-paragraph-{turn_id}-{offset}")
                            });
                        }
                        el.when(top_gap > 0.0, |el| el.mt(px(top_gap)))
                            .when(lead_title, |el| {
                                scaled(el, AgentFont::global(self.cx), 14.5, 22.0)
                                    .when(i > 0, |el| el.pt(px(2.0)))
                            })
                            .child(text)
                            .into_any_element()
                    }
                    Node::Heading(h) => {
                        let (size, lh) = if self.thought_mode {
                            (13.0, 19.5)
                        } else {
                            match h.depth {
                                1 => (19.5, 27.0),
                                2 => (16.5, 24.0),
                                3 => (15.0, 22.0),
                                _ => (13.5, 20.5),
                            }
                        };
                        let subtle_heading = h.depth >= 4 || self.thought_mode;
                        self.base_prose(muted)
                            .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
                            .when(h.depth == 1 && !self.thought_mode, |el| {
                                el.pb(px(7.0))
                                    .border_b_1()
                                    .border_color(theme::tint(theme::edge(), 0.65))
                            })
                            .map(|el| scaled(el, AgentFont::global(self.cx), size, lh))
                            .child(self.inline(
                                &h.children,
                                offset,
                                !subtle_heading,
                                subtle_heading,
                                false,
                            ))
                            .into_any_element()
                    }
                    Node::List(list) => {
                        let first = list.start.unwrap_or(1) as usize;
                        let is_task_list = list
                            .children
                            .iter()
                            .any(|n| matches!(n, Node::ListItem(item) if item.checked.is_some()));
                        let marker_width = if is_task_list {
                            22.0
                        } else if list.ordered {
                            16.0 + 7.5 * (first + list.children.len()).to_string().len() as f32
                        } else {
                            19.0
                        };
                        let row_lh = if self.thought_mode {
                            AgentFont::global(self.cx).line_height_px() * THOUGHT_SIZE
                                / AgentFont::defaults().size
                        } else {
                            AgentFont::global(self.cx).line_height_px()
                        };
                        column()
                            .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
                            .gap(px(if self.thought_mode {
                                4.0
                            } else if depth == 0 {
                                6.0
                            } else {
                                4.0
                            }))
                            .children(list.children.iter().enumerate().filter_map(
                                |(index, item)| {
                                    let Node::ListItem(item) = item else {
                                        return None;
                                    };
                                    let marker = list_marker(
                                        item.checked,
                                        list.ordered,
                                        first + index,
                                        depth,
                                        marker_width,
                                        row_lh,
                                    );
                                    let item_muted = muted || item.checked == Some(true);
                                    Some(
                                        column()
                                            .relative()
                                            .pl(px(marker_width))
                                            .child(marker)
                                            .children(self.blocks(
                                                &item.children,
                                                depth + 1,
                                                item_muted,
                                            )),
                                    )
                                },
                            ))
                            .into_any_element()
                    }
                    Node::Blockquote(q) => self.render_blockquote(&q.children, depth, top_gap),
                    Node::ThematicBreak(_) => div()
                        .w_full()
                        .h(px(1.0))
                        .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
                        .bg(theme::tint(theme::edge(), 0.55))
                        .into_any_element(),
                    Node::Code(code) => self.render_code_block(
                        offset,
                        code.lang.as_deref().unwrap_or_default(),
                        &code.value,
                        top_gap,
                    ),
                    Node::Table(table) => self.render_table(table, offset, top_gap),
                    _ => self
                        .base_prose(muted)
                        .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
                        .child(node.to_string())
                        .into_any_element(),
                };
            prev_kind = Some(curr_kind);
            out.push(element);
        }
        out
    }

    fn render_blockquote(&mut self, children: &[Node], depth: usize, top_gap: f32) -> AnyElement {
        if let Some((alert, body)) = extract_callout_alert(children) {
            let (label, accent, wash) = match alert {
                CalloutKind::Note => ("Note", theme::focus(), theme::tint(theme::focus(), 0.08)),
                CalloutKind::Tip => ("Tip", theme::success(), theme::tint(theme::success(), 0.09)),
                CalloutKind::Important => (
                    "Important",
                    theme::focus(),
                    theme::tint(theme::focus(), 0.11),
                ),
                CalloutKind::Warning => (
                    "Warning",
                    theme::modified(),
                    theme::tint(theme::modified(), 0.10),
                ),
                CalloutKind::Caution => ("Caution", theme::error(), theme::error_wash()),
            };
            return column()
                .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
                .border_l_2()
                .border_color(accent)
                .bg(wash)
                .rounded_r(px(7.0))
                .pl(px(13.0))
                .pr(px(12.0))
                .py(px(9.0))
                .gap(px(4.0))
                .child(
                    div()
                        .font_family(BODY_FONT)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(accent)
                        .child(label),
                )
                .children(self.blocks(&body, depth + 1, false))
                .into_any_element();
        }

        column()
            .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
            .border_l_2()
            .border_color(theme::tint(theme::focus(), 0.55))
            .bg(theme::tint(theme::floor(), 0.55))
            .rounded_r(px(6.0))
            .pl(px(14.0))
            .pr(px(12.0))
            .py(px(8.0))
            .children(self.blocks(children, depth + 1, true))
            .into_any_element()
    }

    fn render_code_block(
        &mut self,
        offset: usize,
        lang_tag: &str,
        raw_code: &str,
        top_gap: f32,
    ) -> AnyElement {
        let trimmed = raw_code
            .strip_suffix("\r\n")
            .or_else(|| raw_code.strip_suffix('\n'))
            .unwrap_or(raw_code);
        let code = trimmed.to_owned();
        let copy_text = code.clone();
        let resolved_lang = resolve_fence_language(lang_tag);
        let is_diff = resolved_lang == Some("diff");
        let header_label = match resolved_lang {
            Some(id) => syntax::language_display_name(Some(id)).to_owned(),
            None if !lang_tag.trim().is_empty() => lang_tag.trim().to_owned(),
            None => "Code".to_owned(),
        };
        let line_count = code.lines().count().max(1);
        let show_line_numbers = line_count >= 3 && !is_diff;
        let copy_target = CopyTarget::CodeBlock(self.turn_id, offset);
        let is_copied = self.host.active_copy() == Some(&copy_target);
        let pane = self.cx.weak_entity();
        let prefix = self.host.id_prefix();
        let copy_id = md_id(
            prefix,
            "code-copy",
            self.turn_id.wrapping_mul(1009) + offset as u64,
        );
        let scroll_id = md_id(
            prefix,
            "code-scroll",
            self.turn_id.wrapping_mul(1009) + offset as u64,
        );

        let body: AnyElement = if is_diff {
            let lines: Vec<AnyElement> = code
                .lines()
                .map(|line| {
                    let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
                        (Some(theme::diff_added()), theme::bone())
                    } else if line.starts_with('-') && !line.starts_with("---") {
                        (Some(theme::diff_removed()), theme::bone())
                    } else if line.starts_with("@@") {
                        (None, theme::focus())
                    } else {
                        (None, theme::ash())
                    };
                    div()
                        .w_full()
                        .px(px(14.0))
                        .when_some(bg, |row, color| row.bg(color))
                        .font_family(theme::mono())
                        .text_size(px(12.5))
                        .line_height(px(20.0))
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            line.to_owned()
                        })
                        .into_any_element()
                })
                .collect();
            div()
                .id(scroll_id)
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .py(px(10.0))
                .flex()
                .flex_col()
                .children(lines)
                .into_any_element()
        } else if show_line_numbers {
            let gutter_digits = line_count.to_string().len();
            let gutter_w = 18.0 + gutter_digits as f32 * 7.5;
            let lines_runs = split_runs_by_line(&code, highlight_code_runs(&code, resolved_lang));
            let rows: Vec<AnyElement> = lines_runs
                .into_iter()
                .enumerate()
                .map(|(idx, (line_str, runs))| {
                    let text = if line_str.is_empty() {
                        StyledText::new(" ")
                    } else {
                        StyledText::new(line_str).with_runs(runs)
                    };
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .child(
                            div()
                                .w(px(gutter_w))
                                .pr(px(12.0))
                                .flex_shrink_0()
                                .text_right()
                                .font_family(theme::mono())
                                .text_size(px(11.5))
                                .line_height(px(20.0))
                                .text_color(theme::tint(theme::git_ignored(), 0.72))
                                .child(format!("{}", idx + 1)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .pr(px(14.0))
                                .font_family(theme::mono())
                                .text_size(px(12.5))
                                .line_height(px(20.0))
                                .text_color(theme::bone())
                                .whitespace_nowrap()
                                .child(text),
                        )
                        .into_any_element()
                })
                .collect();
            div()
                .id(scroll_id)
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .py(px(10.0))
                .pl(px(4.0))
                .flex()
                .flex_col()
                .children(rows)
                .into_any_element()
        } else {
            let runs = highlight_code_runs(&code, resolved_lang);
            let styled_code = StyledText::new(code).with_runs(runs);
            div()
                .id(scroll_id)
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .px(px(14.0))
                .py(px(10.0))
                .font_family(theme::mono())
                .text_size(px(12.5))
                .line_height(px(20.0))
                .text_color(theme::bone())
                .whitespace_nowrap()
                .child(styled_code)
                .into_any_element()
        };

        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
            .rounded(px(9.0))
            .bg(theme::floor())
            .border_1()
            .border_color(theme::tint(theme::edge(), 0.7))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(30.0))
                    .flex_shrink_0()
                    .px(px(12.0))
                    .bg(theme::chrome())
                    .border_b_1()
                    .border_color(theme::tint(theme::edge(), 0.65))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(chrome::CHROME_FONT)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(px(11.5))
                                    .text_color(theme::ash())
                                    .child(header_label),
                            )
                            .when(line_count >= 3, |row| {
                                row.child(
                                    div()
                                        .font_family(theme::mono())
                                        .text_size(px(10.5))
                                        .text_color(theme::git_ignored())
                                        .child(format!("{line_count} lines")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id(copy_id)
                            .tab_index(0)
                            .focus_visible(|s| s.bg(theme::selection()))
                            .px(px(6.0))
                            .h(px(21.0))
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .cursor_pointer()
                            .font_family(chrome::CHROME_FONT)
                            .text_size(px(11.0))
                            .text_color(if is_copied {
                                theme::success()
                            } else {
                                theme::git_ignored()
                            })
                            .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                            .on_click(move |_, _, cx| {
                                let _ = pane.update(cx, |v, cx| {
                                    v.copy_text(copy_target.clone(), copy_text.clone(), cx);
                                });
                            })
                            .child(icon_svg(
                                if is_copied {
                                    "icons/check.svg"
                                } else {
                                    "icons/copy.svg"
                                },
                                11.0,
                                if is_copied {
                                    theme::success()
                                } else {
                                    theme::git_ignored()
                                },
                            ))
                            .child(if is_copied { "Copied" } else { "Copy" }),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_table(
        &mut self,
        table: &::markdown::mdast::Table,
        offset: usize,
        top_gap: f32,
    ) -> AnyElement {
        let model = TableModel::from_mdast(table);
        if model.cols == 0 {
            return div().into_any_element();
        }
        let sort = self.host.table_sort(self.turn_id, offset);
        let row_order = model.sorted_row_indices(sort);
        let sizing = model.compute_column_sizing();
        let md_target = CopyTarget::TableMarkdown(self.turn_id, offset);
        let csv_target = CopyTarget::TableCsv(self.turn_id, offset);
        let copied_md = self.host.active_copy() == Some(&md_target);
        let copied_csv = self.host.active_copy() == Some(&csv_target);
        let md_export = model.to_markdown(&row_order);
        let csv_export = model.to_csv(&row_order);
        let turn_id = self.turn_id;
        let prefix = self.host.id_prefix();
        let pane_md = self.cx.weak_entity();
        let pane_csv = self.cx.weak_entity();
        let pane_reset = self.cx.weak_entity();

        let row_count = model.body_rows.len();
        let summary_text = format!(
            "{} {} · {} {}",
            row_count,
            if row_count == 1 { "row" } else { "rows" },
            model.cols,
            if model.cols == 1 { "col" } else { "cols" },
        );
        let sort_summary = sort.and_then(|s| {
            let name = model.headers_plain.get(s.col)?.trim();
            let arrow = match s.dir {
                TableSortDir::Asc => "↑",
                TableSortDir::Desc => "↓",
            };
            Some(if name.is_empty() {
                format!("Sorted {arrow}")
            } else {
                format!("Sorted by {name} {arrow}")
            })
        });

        let base_id = turn_id.wrapping_mul(10_007).wrapping_add(offset as u64);

        // Top subtle utility bar: metadata + active sort indicator + copy as MD / CSV.
        let top_bar = div()
            .h(px(30.0))
            .px(px(12.0))
            .bg(theme::chrome())
            .border_b_1()
            .border_color(theme::tint(theme::edge(), 0.55))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w_0()
                    .child(
                        div()
                            .font_family(theme::mono())
                            .text_size(px(10.5))
                            .text_color(theme::git_ignored())
                            .whitespace_nowrap()
                            .child(summary_text),
                    )
                    .when_some(sort_summary, |row, label| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(theme::focus())
                                .child(label),
                        )
                        .child(
                            div()
                                .id(md_id(prefix, "tbl-reset", base_id))
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .text_size(px(10.5))
                                .text_color(theme::git_ignored())
                                .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                                .on_click(move |_, _, cx| {
                                    let _ = pane_reset.update(cx, |v, cx| {
                                        v.reset_table_sort(turn_id, offset, cx);
                                    });
                                })
                                .child("Reset"),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(table_copy_btn(
                        md_id(prefix, "tbl-md", base_id),
                        if copied_md { "Copied" } else { "MD" },
                        copied_md,
                        "Copy table as Markdown",
                        move |_, _, cx| {
                            let _ = pane_md.update(cx, |v, cx| {
                                v.copy_text(md_target.clone(), md_export.clone(), cx);
                            });
                        },
                    ))
                    .child(table_copy_btn(
                        md_id(prefix, "tbl-csv", base_id),
                        if copied_csv { "Copied" } else { "CSV" },
                        copied_csv,
                        "Copy table as CSV",
                        move |_, _, cx| {
                            let _ = pane_csv.update(cx, |v, cx| {
                                v.copy_text(csv_target.clone(), csv_export.clone(), cx);
                            });
                        },
                    )),
            );

        // Header row with click-to-sort columns and natural proportional widths.
        let header_cells: Vec<AnyElement> = (0..model.cols)
            .map(|col_idx| {
                let effective_align = model.effective_align(col_idx);
                let is_sorted = sort.filter(|s| s.col == col_idx);
                let sort_glyph = is_sorted.map(|s| match s.dir {
                    TableSortDir::Asc => "↑",
                    TableSortDir::Desc => "↓",
                });
                let cell_content = match model.header_cells.get(col_idx).and_then(|c| *c) {
                    Some(Node::TableCell(cell)) => self.inline(
                        &cell.children,
                        cell.position.as_ref().map_or(offset, |p| p.start.offset),
                        true,
                        false,
                        false,
                    ),
                    _ => div().into_any_element(),
                };
                let pane_sort = self.cx.weak_entity();
                let mut cell = div()
                    .id(md_id(
                        prefix,
                        "tbl-hdr",
                        base_id.wrapping_mul(31) + col_idx as u64,
                    ))
                    .debug_selector(move || {
                        format!("{prefix}-table-hdr-{turn_id}-{offset}-{col_idx}")
                    })
                    .tab_index(0)
                    .cursor_pointer()
                    .min_w_0()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(8.5))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .when(effective_align == AlignKind::Center, |el| {
                        el.justify_center()
                    })
                    .when(effective_align == AlignKind::Right, |el| el.justify_end())
                    .when(col_idx > 0, |el| {
                        el.border_l_1()
                            .border_color(theme::tint(theme::edge(), 0.28))
                    })
                    .when(is_sorted.is_some(), |el| {
                        el.bg(theme::tint(theme::focus(), 0.08))
                    })
                    .hover(|s| s.bg(theme::panel_hover()))
                    .focus_visible(|s| s.bg(theme::selection()))
                    .tooltip(text_tooltip("Sort column"))
                    .on_click(move |_, _, cx| {
                        let _ = pane_sort.update(cx, |v, cx| {
                            v.cycle_table_sort(turn_id, offset, col_idx, cx);
                        });
                    });
                cell = apply_col_width(cell, &sizing, col_idx);
                cell.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .font_family(BODY_FONT)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(if is_sorted.is_some() {
                            theme::focus()
                        } else {
                            theme::bone()
                        })
                        .when(effective_align == AlignKind::Center, |el| el.text_center())
                        .when(effective_align == AlignKind::Right, |el| el.text_right())
                        .child(cell_content),
                )
                .when_some(sort_glyph, |el, glyph| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .font_family(theme::mono())
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(11.0))
                            .text_color(theme::focus())
                            .child(glyph),
                    )
                })
                .into_any_element()
            })
            .collect();

        let header_row = div()
            .w_full()
            .flex()
            .bg(theme::tint(theme::chrome(), 0.85))
            .border_b_1()
            .border_color(theme::tint(theme::edge(), 0.85))
            .children(header_cells);

        // Body rows with hover scanline, subtle zebra tint, semantic badges, and tabular numerals.
        let lead_col_is_key = model.first_column_is_label();
        let body_rows: Vec<AnyElement> = row_order
            .iter()
            .enumerate()
            .map(|(visual_idx, &src_idx)| {
                let is_zebra = visual_idx % 2 == 1;
                let row_cells = &model.body_rows[src_idx];
                let row_plain = &model.body_plain[src_idx];
                let cells: Vec<AnyElement> = (0..model.cols)
                    .map(|col_idx| {
                        let effective_align = model.effective_align(col_idx);
                        let is_sorted_col = sort.is_some_and(|s| s.col == col_idx);
                        let plain = row_plain
                            .get(col_idx)
                            .map(String::as_str)
                            .unwrap_or("")
                            .trim();
                        let cell_node = row_cells.get(col_idx).and_then(|c| *c);
                        let inner = self.render_table_cell_inner(
                            cell_node,
                            plain,
                            offset,
                            col_idx,
                            effective_align,
                            model.col_numeric[col_idx],
                            lead_col_is_key && col_idx == 0,
                        );
                        let mut cell = div()
                            .min_w_0()
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(8.5))
                            .flex()
                            .items_start()
                            .when(effective_align == AlignKind::Center, |el| {
                                el.justify_center()
                            })
                            .when(effective_align == AlignKind::Right, |el| el.justify_end())
                            .when(col_idx > 0, |el| {
                                el.border_l_1()
                                    .border_color(theme::tint(theme::edge(), 0.22))
                            })
                            .when(is_sorted_col, |el| {
                                el.bg(theme::tint(theme::focus(), 0.035))
                            })
                            .child(inner);
                        cell = apply_col_width(cell, &sizing, col_idx);
                        cell.into_any_element()
                    })
                    .collect();

                div()
                    .id(md_id(
                        prefix,
                        "tbl-row",
                        base_id.wrapping_mul(97) + visual_idx as u64,
                    ))
                    .w_full()
                    .flex()
                    .when(is_zebra, |el| el.bg(theme::tint(theme::canvas(), 0.32)))
                    .when(visual_idx > 0, |el| {
                        el.border_t_1()
                            .border_color(theme::tint(theme::edge(), 0.4))
                    })
                    .hover(|s| s.bg(theme::tint(theme::panel_hover(), 0.68)))
                    .children(cells)
                    .into_any_element()
            })
            .collect();

        let grid_inner = div()
            .when(sizing.needs_hscroll, |el| el.w(px(sizing.total_px)))
            .when(!sizing.needs_hscroll, |el| el.w_full())
            .min_w_0()
            .flex()
            .flex_col()
            .child(header_row)
            .children(body_rows);

        let grid_container: AnyElement = if sizing.needs_hscroll {
            div()
                .id(md_id(prefix, "tbl-scroll", base_id))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .child(grid_inner)
                .into_any_element()
        } else {
            grid_inner.into_any_element()
        };

        column()
            .debug_selector(move || format!("{prefix}-table-{turn_id}-{offset}"))
            .when(top_gap > 0.0, |el| el.mt(px(top_gap)))
            .rounded(px(10.0))
            .bg(theme::floor())
            .border_1()
            .border_color(theme::tint(theme::edge(), 0.78))
            .overflow_hidden()
            .child(top_bar)
            .child(grid_container)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_table_cell_inner(
        &mut self,
        cell: Option<&Node>,
        plain: &str,
        fallback_offset: usize,
        col_idx: usize,
        align: AlignKind,
        col_is_numeric: bool,
        emphasize_key: bool,
    ) -> AnyElement {
        let Some(Node::TableCell(tc)) = cell else {
            return div().into_any_element();
        };

        // Semantic status badge for plain single-status cells (without links or inline code).
        if is_plain_text_only(&tc.children)
            && let Some(badge) = classify_status_badge(plain)
        {
            return render_status_badge(badge, plain).into_any_element();
        }

        // Crisp tabular monospace numerals for numeric/metric columns and pure numeric cells.
        if is_plain_text_only(&tc.children) && (col_is_numeric || is_numeric_cell(plain)) {
            let color = if is_positive_delta(plain) {
                theme::success()
            } else if is_negative_delta(plain) {
                theme::error()
            } else if plain == "—" || plain == "-" || plain.eq_ignore_ascii_case("n/a") {
                theme::git_ignored()
            } else {
                theme::bone()
            };
            return div()
                .w_full()
                .min_w_0()
                .font_family(theme::mono())
                .text_size(px(12.5))
                .line_height(px(19.5))
                .text_color(color)
                .when(align == AlignKind::Center, |el| el.text_center())
                .when(align == AlignKind::Right, |el| el.text_right())
                .child(plain.to_owned())
                .into_any_element();
        }

        let cell_offset = tc.position.as_ref().map_or(
            fallback_offset.wrapping_add(col_idx.wrapping_mul(17)),
            |p| p.start.offset,
        );
        let inline = self.inline(&tc.children, cell_offset, false, false, emphasize_key);
        scaled(prose(self.cx), AgentFont::global(self.cx), 13.0, 19.5)
            .when(align == AlignKind::Center, |el| el.text_center())
            .when(align == AlignKind::Right, |el| el.text_right())
            .child(inline)
            .into_any_element()
    }

    fn inline(
        &mut self,
        children: &[Node],
        offset: usize,
        title: bool,
        muted: bool,
        medium_weight: bool,
    ) -> AnyElement {
        let parsed = Inline::new(
            children,
            title,
            muted,
            medium_weight,
            AgentFont::global(self.cx).family.clone(),
        );
        let plain: SharedString = parsed.plain.into();
        let styled = StyledText::new(plain.clone()).with_runs(parsed.runs);
        #[cfg(test)]
        if !self.thought_mode {
            self.host
                .record_markdown_layout(self.cx, self.turn_id, offset, &styled);
        }
        let layout = styled.layout().clone();
        let prefix = self.host.id_prefix();
        let text_el = if parsed.links.is_empty() {
            styled.into_any_element()
        } else {
            let (ranges, destinations): (Vec<_>, Vec<_>) = parsed.links.into_iter().unzip();
            let pane = self.cx.weak_entity();
            InteractiveText::new(
                (
                    SharedString::from(format!(
                        "{prefix}-link-{}-{}",
                        self.turn_id, self.thought_mode as u8
                    )),
                    offset,
                ),
                styled,
            )
            .on_click(ranges, move |i, _, cx| {
                let _ = pane.update(cx, |view, cx| {
                    view.open_markdown_link(&destinations[i], cx);
                });
            })
            .into_any_element()
        };

        if parsed.code_ranges.is_empty() {
            text_el
        } else {
            InlineCodeElement {
                inner: text_el,
                layout,
                plain,
                code_ranges: parsed.code_ranges,
            }
            .into_any_element()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

fn extract_callout_alert(children: &[Node]) -> Option<(CalloutKind, Vec<Node>)> {
    let Node::Paragraph(first_para) = children.first()? else {
        return None;
    };
    let Node::Text(first_text) = first_para.children.first()? else {
        return None;
    };
    let trimmed = first_text.value.trim_start();
    let (kind, rest) = if let Some(r) = trimmed.strip_prefix("[!NOTE]") {
        (CalloutKind::Note, r)
    } else if let Some(r) = trimmed.strip_prefix("[!TIP]") {
        (CalloutKind::Tip, r)
    } else if let Some(r) = trimmed.strip_prefix("[!IMPORTANT]") {
        (CalloutKind::Important, r)
    } else if let Some(r) = trimmed.strip_prefix("[!WARNING]") {
        (CalloutKind::Warning, r)
    } else if let Some(r) = trimmed.strip_prefix("[!CAUTION]") {
        (CalloutKind::Caution, r)
    } else {
        return None;
    };
    let rest_trimmed = rest.trim_start_matches([' ', '\t', '\r', '\n']);
    let mut new_body = Vec::with_capacity(children.len());
    let mut new_para_children = Vec::with_capacity(first_para.children.len());
    if !rest_trimmed.is_empty() {
        let mut t = first_text.clone();
        t.value = rest_trimmed.to_owned();
        new_para_children.push(Node::Text(t));
    }
    let mut skip_leading_break = rest_trimmed.is_empty();
    for child in first_para.children.iter().skip(1) {
        if skip_leading_break && matches!(child, Node::Break(_)) {
            skip_leading_break = false;
            continue;
        }
        skip_leading_break = false;
        new_para_children.push(child.clone());
    }
    if !new_para_children.is_empty() {
        let mut p = first_para.clone();
        p.children = new_para_children;
        new_body.push(Node::Paragraph(p));
    }
    new_body.extend(children.iter().skip(1).cloned());
    Some((kind, new_body))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusBadgeKind {
    Positive,
    Negative,
    Caution,
}

fn is_plain_text_only(children: &[Node]) -> bool {
    !children.is_empty() && children.iter().all(|n| matches!(n, Node::Text(_)))
}

fn classify_status_badge(raw: &str) -> Option<StatusBadgeKind> {
    let clean = raw
        .trim()
        .trim_start_matches(['✓', '✔', '✕', '✖', '×', '•', '●', '○', '◌', '⚠', ' '])
        .trim();
    if clean.is_empty() || clean.len() > 20 {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    match lower.as_str() {
        "pass" | "passed" | "ok" | "done" | "fixed" | "yes" | "enabled" | "complete"
        | "completed" | "active" | "added" | "ready" | "shipped" | "valid" | "clean" => {
            Some(StatusBadgeKind::Positive)
        }
        "fail" | "failed" | "error" | "no" | "removed" | "broken" | "blocked" | "disabled"
        | "deleted" | "invalid" | "missing" => Some(StatusBadgeKind::Negative),
        "pending" | "in progress" | "warning" | "warn" | "partial" | "changed" | "updated"
        | "wip" | "draft" | "modified" | "review" | "skipped" | "paused" => {
            Some(StatusBadgeKind::Caution)
        }
        _ => None,
    }
}

fn render_status_badge(kind: StatusBadgeKind, text: &str) -> Div {
    let (bg, border, fg) = match kind {
        StatusBadgeKind::Positive => (
            theme::diff_added(),
            theme::tint(theme::success(), 0.35),
            theme::success(),
        ),
        StatusBadgeKind::Negative => (
            theme::error_wash(),
            theme::tint(theme::error(), 0.35),
            theme::error(),
        ),
        StatusBadgeKind::Caution => (
            theme::tint(theme::modified(), 0.14),
            theme::tint(theme::modified(), 0.35),
            theme::modified(),
        ),
    };
    let clean = text
        .trim()
        .trim_start_matches(['✓', '✔', '✕', '✖', '×', '•', '●', ' '])
        .trim();
    let label = if clean.is_empty() { text.trim() } else { clean };
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(5.0))
        .px(px(7.5))
        .py(px(1.5))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(div().size(px(5.0)).rounded_full().bg(fg).flex_shrink_0())
        .child(
            div()
                .font_family(BODY_FONT)
                .font_weight(FontWeight::MEDIUM)
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(fg)
                .whitespace_nowrap()
                .child(label.to_owned()),
        )
}

fn is_positive_delta(s: &str) -> bool {
    s.starts_with('+')
        && s.len() > 1
        && s[1..].chars().any(|c| c.is_ascii_digit())
        && s[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | 'x' | 's' | 'm' | 'k'))
}

fn is_negative_delta(s: &str) -> bool {
    let rest = s.strip_prefix('-').or_else(|| s.strip_prefix('−'));
    rest.is_some_and(|r| {
        !r.is_empty()
            && r.chars().any(|c| c.is_ascii_digit())
            && r.chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | 'x' | 's' | 'm' | 'k'))
    })
}

pub(crate) fn is_numeric_cell(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if matches!(s, "—" | "–" | "-") || s.eq_ignore_ascii_case("n/a") {
        return true;
    }
    let stripped = s
        .trim_start_matches(['#', '$', '€', '£', '+', '-', '−', '~', '<', '>'])
        .trim_end_matches(['%', 'x', 'X', 's', 'm', 'k', 'K', 'M', 'G', 'B', 'b', 'p']);
    // Handle units like `ms`, `px`, `KB`, `MB`, `GB`, `us`, `ns`.
    let stripped = stripped
        .strip_suffix("ms")
        .or_else(|| stripped.strip_suffix("px"))
        .or_else(|| stripped.strip_suffix("KB"))
        .or_else(|| stripped.strip_suffix("MB"))
        .or_else(|| stripped.strip_suffix("GB"))
        .or_else(|| stripped.strip_suffix("KiB"))
        .or_else(|| stripped.strip_suffix("MiB"))
        .unwrap_or(stripped)
        .trim();
    if stripped.is_empty() || !stripped.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    stripped
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '/' | ':' | '–' | '-'))
}

fn parse_sortable_number(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let normalized = s.replace('−', "-").replace(',', "");
    let trimmed = normalized
        .trim_start_matches(['#', '$', '€', '£', '~'])
        .trim_end_matches(['%', 'x', 'X']);
    let trimmed = trimmed
        .strip_suffix("ms")
        .or_else(|| trimmed.strip_suffix("px"))
        .or_else(|| trimmed.strip_suffix('s'))
        .or_else(|| trimmed.strip_suffix('k'))
        .or_else(|| trimmed.strip_suffix('K'))
        .unwrap_or(trimmed)
        .trim();
    trimmed.parse::<f64>().ok()
}

pub(crate) fn compare_table_cells(a: &str, b: &str) -> Ordering {
    let ta = a.trim();
    let tb = b.trim();
    match (ta.is_empty(), tb.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    if let (Some(na), Some(nb)) = (parse_sortable_number(ta), parse_sortable_number(tb))
        && let Some(ord) = na.partial_cmp(&nb)
    {
        return ord;
    }
    ta.to_ascii_lowercase().cmp(&tb.to_ascii_lowercase())
}

fn extract_plain_text(node: &Node, out: &mut String) {
    match node {
        Node::Text(t) => out.push_str(&t.value),
        Node::InlineCode(c) => out.push_str(&c.value),
        Node::Break(_) => out.push(' '),
        Node::Image(img) => out.push_str(&img.alt),
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    extract_plain_text(child, out);
                }
            }
        }
    }
}

fn plain_text_of_cell(cell: Option<&Node>) -> String {
    let mut s = String::new();
    if let Some(node) = cell {
        extract_plain_text(node, &mut s);
    }
    s.trim().to_owned()
}

struct TableModel<'a> {
    cols: usize,
    align: Vec<AlignKind>,
    header_cells: Vec<Option<&'a Node>>,
    headers_plain: Vec<String>,
    body_rows: Vec<Vec<Option<&'a Node>>>,
    body_plain: Vec<Vec<String>>,
    col_numeric: Vec<bool>,
}

struct ColumnSizing {
    needs_hscroll: bool,
    total_px: f32,
    shares: Vec<f32>,
    pixels: Vec<f32>,
}

impl<'a> TableModel<'a> {
    fn from_mdast(table: &'a ::markdown::mdast::Table) -> Self {
        let mut rows: Vec<&'a [Node]> = table
            .children
            .iter()
            .filter_map(|r| match r {
                Node::TableRow(row) => Some(row.children.as_slice()),
                _ => None,
            })
            .collect();
        let cols = table
            .align
            .len()
            .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
        if cols == 0 || rows.is_empty() {
            return Self {
                cols: 0,
                align: Vec::new(),
                header_cells: Vec::new(),
                headers_plain: Vec::new(),
                body_rows: Vec::new(),
                body_plain: Vec::new(),
                col_numeric: Vec::new(),
            };
        }
        let header_slice = rows.remove(0);
        let header_cells: Vec<Option<&'a Node>> = (0..cols).map(|j| header_slice.get(j)).collect();
        let headers_plain: Vec<String> = header_cells
            .iter()
            .map(|c| plain_text_of_cell(*c))
            .collect();

        let body_rows: Vec<Vec<Option<&'a Node>>> = rows
            .into_iter()
            .map(|r| (0..cols).map(|j| r.get(j)).collect())
            .collect();
        let body_plain: Vec<Vec<String>> = body_rows
            .iter()
            .map(|r| r.iter().map(|c| plain_text_of_cell(*c)).collect())
            .collect();

        let col_numeric: Vec<bool> = (0..cols)
            .map(|j| {
                let non_empty: Vec<&str> = body_plain
                    .iter()
                    .filter_map(|row| {
                        let s = row.get(j)?.trim();
                        (!s.is_empty()).then_some(s)
                    })
                    .collect();
                !non_empty.is_empty() && non_empty.iter().all(|s| is_numeric_cell(s))
            })
            .collect();

        let align: Vec<AlignKind> = (0..cols)
            .map(|j| table.align.get(j).copied().unwrap_or(AlignKind::None))
            .collect();

        Self {
            cols,
            align,
            header_cells,
            headers_plain,
            body_rows,
            body_plain,
            col_numeric,
        }
    }

    fn effective_align(&self, col: usize) -> AlignKind {
        match self.align.get(col).copied().unwrap_or(AlignKind::None) {
            AlignKind::None if self.col_numeric.get(col).copied().unwrap_or(false) => {
                AlignKind::Right
            }
            explicit => explicit,
        }
    }

    fn first_column_is_label(&self) -> bool {
        if self.cols < 2 || self.col_numeric.first().copied().unwrap_or(false) {
            return false;
        }
        let max_len = self
            .body_plain
            .iter()
            .filter_map(|r| r.first())
            .map(|s| s.chars().count())
            .max()
            .unwrap_or(0);
        (1..=36).contains(&max_len)
    }

    fn sorted_row_indices(&self, sort: Option<TableSort>) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.body_rows.len()).collect();
        if let Some(sort) = sort
            && sort.col < self.cols
        {
            indices.sort_by(|&a, &b| {
                let ca = self.body_plain[a]
                    .get(sort.col)
                    .map(String::as_str)
                    .unwrap_or("");
                let cb = self.body_plain[b]
                    .get(sort.col)
                    .map(String::as_str)
                    .unwrap_or("");
                let ord = compare_table_cells(ca, cb);
                match sort.dir {
                    TableSortDir::Asc => ord,
                    TableSortDir::Desc => ord.reverse(),
                }
            });
        }
        indices
    }

    fn compute_column_sizing(&self) -> ColumnSizing {
        let mut mins = Vec::with_capacity(self.cols);
        let mut weights = Vec::with_capacity(self.cols);
        let mut ideals = Vec::with_capacity(self.cols);

        for j in 0..self.cols {
            let hdr_chars = self.headers_plain[j].chars().count();
            let mut lengths: Vec<usize> = self
                .body_plain
                .iter()
                .map(|r| r.get(j).map_or(0, |s| s.chars().count()))
                .collect();
            lengths.sort_unstable();
            let max_chars = lengths.last().copied().unwrap_or(0);
            let p85_chars = if lengths.is_empty() {
                0
            } else {
                lengths[((lengths.len() - 1) * 85) / 100]
            };
            let longest_word = self
                .body_plain
                .iter()
                .filter_map(|r| r.get(j))
                .flat_map(|s| s.split_whitespace())
                .map(|w| w.chars().count())
                .max()
                .unwrap_or(0)
                .min(24);
            let typical = p85_chars.max(hdr_chars);

            let is_tiny_index =
                (self.col_numeric[j] || hdr_chars <= 2) && max_chars <= 5 && hdr_chars <= 5;
            let is_compact_col = max_chars <= 16 && hdr_chars <= 14;

            let min_px = if is_tiny_index {
                48.0_f32.max(hdr_chars as f32 * 8.0 + 30.0)
            } else if is_compact_col {
                (typical as f32 * 7.8 + 34.0).clamp(72.0, 148.0)
            } else {
                (longest_word as f32 * 7.2 + 32.0).clamp(112.0, 196.0)
            };

            let ideal_px = if is_tiny_index {
                min_px.max(54.0)
            } else if is_compact_col {
                (max_chars.max(hdr_chars) as f32 * 8.0 + 34.0).clamp(84.0, 168.0)
            } else {
                (typical as f32 * 7.4 + 36.0).clamp(160.0, 340.0)
            };

            // Weight determines share of table width when fitting without horizontal scroll.
            let weight = if is_tiny_index {
                0.55
            } else if is_compact_col {
                0.95 + (typical as f32 / 18.0)
            } else {
                1.6 + (typical as f32).sqrt() * 0.72
            };

            mins.push(min_px);
            ideals.push(ideal_px);
            weights.push(weight);
        }

        let sum_mins: f32 = mins.iter().sum();
        let needs_hscroll = sum_mins > STREAM_TABLE_FIT_PX || self.cols >= 6;
        let total_px = ideals.iter().sum::<f32>().max(STREAM_TABLE_FIT_PX);

        // Compute proportional shares for fit-to-width mode, respecting minimum fractions.
        let sum_weights: f32 = weights.iter().sum::<f32>().max(0.001);
        let mut shares: Vec<f32> = weights.iter().map(|w| w / sum_weights).collect();
        // Ensure no tiny column dips below its readable floor share.
        for j in 0..self.cols {
            let floor_share = (mins[j] / STREAM_TABLE_FIT_PX).min(0.45);
            if shares[j] < floor_share {
                shares[j] = floor_share;
            }
        }
        let share_sum: f32 = shares.iter().sum::<f32>().max(0.001);
        for s in &mut shares {
            *s /= share_sum;
        }

        ColumnSizing {
            needs_hscroll,
            total_px,
            shares,
            pixels: ideals,
        }
    }

    fn to_markdown(&self, order: &[usize]) -> String {
        let mut out = String::new();
        let write_row = |out: &mut String, cells: &[String]| {
            out.push('|');
            for cell in cells {
                out.push(' ');
                out.push_str(&cell.replace('|', "\\|").replace('\n', " "));
                out.push_str(" |");
            }
            out.push('\n');
        };
        write_row(&mut out, &self.headers_plain);
        out.push('|');
        for &a in &self.align {
            match a {
                AlignKind::Left => out.push_str(" :--- |"),
                AlignKind::Center => out.push_str(" :---: |"),
                AlignKind::Right => out.push_str(" ---: |"),
                AlignKind::None => out.push_str(" --- |"),
            }
        }
        out.push('\n');
        for &idx in order {
            write_row(&mut out, &self.body_plain[idx]);
        }
        out
    }

    fn to_csv(&self, order: &[usize]) -> String {
        let mut out = String::new();
        let write_csv_row = |out: &mut String, cells: &[String]| {
            for (i, cell) in cells.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if cell.contains([',', '"', '\n', '\r']) {
                    out.push('"');
                    out.push_str(&cell.replace('"', "\"\""));
                    out.push('"');
                } else {
                    out.push_str(cell);
                }
            }
            out.push('\n');
        };
        write_csv_row(&mut out, &self.headers_plain);
        for &idx in order {
            write_csv_row(&mut out, &self.body_plain[idx]);
        }
        out
    }
}

fn apply_col_width<E: Styled>(el: E, sizing: &ColumnSizing, col: usize) -> E {
    if sizing.needs_hscroll {
        el.w(px(sizing.pixels[col]))
    } else {
        el.w(gpui::relative(sizing.shares[col]))
    }
}

fn table_copy_btn(
    id: impl Into<ElementId>,
    label: &'static str,
    copied: bool,
    tooltip: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let fg: Rgba = if copied {
        theme::success()
    } else {
        theme::git_ignored()
    };
    div()
        .id(id)
        .tab_index(0)
        .h(px(21.0))
        .px(px(6.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .font_family(chrome::CHROME_FONT)
        .text_size(px(11.0))
        .text_color(fg)
        .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
        .focus_visible(|s| s.bg(theme::selection()))
        .tooltip(text_tooltip(tooltip))
        .on_click(on_click)
        .child(icon_svg(
            if copied {
                "icons/check.svg"
            } else {
                "icons/copy.svg"
            },
            10.5,
            fg,
        ))
        .child(label)
}

fn list_marker(
    checked: Option<bool>,
    ordered: bool,
    number: usize,
    depth: usize,
    marker_width: f32,
    line_height: f32,
) -> Div {
    let base = div()
        .absolute()
        .top_0()
        .left_0()
        .w(px(marker_width))
        .h(px(line_height))
        .flex()
        .items_center();

    if let Some(is_checked) = checked {
        return base.child(
            div()
                .size(px(14.0))
                .rounded(px(3.5))
                .border_1()
                .flex()
                .items_center()
                .justify_center()
                .when(is_checked, |el| {
                    el.bg(theme::diff_added())
                        .border_color(theme::success())
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::success())
                        .child("✓")
                })
                .when(!is_checked, |el| {
                    el.bg(theme::floor()).border_color(theme::edge())
                }),
        );
    }

    if ordered {
        return base
            .justify_end()
            .pr(px(7.0))
            .font_family(theme::mono())
            .text_size(px(12.0))
            .text_color(theme::git_ignored())
            .child(format!("{number}."));
    }

    let bullet = match depth {
        0 => div()
            .size(px(4.5))
            .rounded_full()
            .bg(theme::tint(theme::ash(), 0.78)),
        1 => div()
            .size(px(4.5))
            .rounded_full()
            .border_1()
            .border_color(theme::tint(theme::ash(), 0.75)),
        _ => div()
            .size(px(3.5))
            .rounded(px(1.0))
            .bg(theme::git_ignored()),
    };

    base.justify_center().pr(px(4.0)).child(bullet)
}

/// Split syntax-highlighted `TextRun`s along `\n` boundaries so each line can be
/// rendered beside an aligned line-number gutter.
fn split_runs_by_line(code: &str, runs: Vec<TextRun>) -> Vec<(String, Vec<TextRun>)> {
    let mut lines: Vec<(String, Vec<TextRun>)> = Vec::new();
    let mut cur_text = String::new();
    let mut cur_runs: Vec<TextRun> = Vec::new();
    let mut pos = 0usize;

    for run in runs {
        let end = (pos + run.len).min(code.len());
        let slice = &code[pos..end];
        pos = end;
        let mut parts = slice.split('\n').peekable();
        while let Some(part) = parts.next() {
            let clean = part.strip_suffix('\r').unwrap_or(part);
            if !clean.is_empty() {
                let mut r = run.clone();
                r.len = clean.len();
                cur_text.push_str(clean);
                cur_runs.push(r);
            }
            if parts.peek().is_some() {
                lines.push((std::mem::take(&mut cur_text), std::mem::take(&mut cur_runs)));
            }
        }
    }
    lines.push((cur_text, cur_runs));
    lines
}

/// Wraps `StyledText` or `InteractiveText` to paint rounded pill backgrounds behind
/// inline code spans without changing text layout or injecting padding characters.
struct InlineCodeElement {
    inner: AnyElement,
    layout: TextLayout,
    plain: SharedString,
    code_ranges: Vec<Range<usize>>,
}

impl IntoElement for InlineCodeElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for InlineCodeElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.inner.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.inner.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let pill_bg = if theme::appearance().is_dark() {
            theme::tint(theme::bone(), 0.075)
        } else {
            theme::tint(theme::bone(), 0.055)
        };
        let pill_border = theme::tint(theme::edge(), 0.42);
        let line_height = self.layout.line_height();
        let text_bounds = self.layout.bounds();
        let x_pad = px(1.5);
        let y_inset = px(2.5);
        let pill_h = (line_height - y_inset * 2.0).max(px(12.0));

        for range in &self.code_ranges {
            for (y, x_start, x_end) in
                code_range_segments(&self.layout, &self.plain, range.clone(), text_bounds)
            {
                let left = (x_start - x_pad).max(text_bounds.left() - x_pad);
                let right = (x_end + x_pad).min(text_bounds.right() + x_pad);
                let width = right - left;
                if width <= px(0.0) {
                    continue;
                }
                let pill_bounds = Bounds::new(point(left, y + y_inset), size(width, pill_h));
                window.paint_quad(quad(
                    pill_bounds,
                    px(4.5),
                    pill_bg,
                    px(1.0),
                    pill_border,
                    BorderStyle::Solid,
                ));
            }
        }

        self.inner.paint(window, cx);
    }
}

/// Compute `(line_y, x_start, x_end)` visual segments for a UTF-8 byte range,
/// handling both single-line spans and spans that wrap across lines.
fn code_range_segments(
    layout: &TextLayout,
    plain: &str,
    range: Range<usize>,
    bounds: Bounds<Pixels>,
) -> Vec<(Pixels, Pixels, Pixels)> {
    let mut segments = Vec::new();
    if range.start >= range.end || range.end > plain.len() {
        return segments;
    }

    if let (Some(p0), Some(p1)) = (
        layout.position_for_index(range.start),
        layout.position_for_index(range.end),
    ) && p0.y == p1.y
        && p1.x > p0.x
    {
        segments.push((p0.y, p0.x, p1.x));
        return segments;
    }

    // Multi-line or wrap-boundary span: group consecutive characters sharing a visual line.
    let mut active: Option<(Pixels, Pixels, Pixels)> = None;
    let slice = &plain[range.clone()];
    for (rel_idx, ch) in slice.char_indices() {
        let start = range.start + rel_idx;
        let end = start + ch.len_utf8();
        if ch == '\n' || ch == '\r' {
            if let Some(seg) = active.take() {
                segments.push(seg);
            }
            continue;
        }
        let (Some(p0), Some(p1)) = (
            layout.position_for_index(start),
            layout.position_for_index(end),
        ) else {
            continue;
        };
        let (y, x0, x1) = if p0.y == p1.y {
            (p0.y, p0.x, p1.x)
        } else {
            // `start` sat on a wrap boundary, so this glyph starts at the left edge of `p1.y`.
            (p1.y, bounds.left(), p1.x)
        };
        if x1 <= x0 {
            continue;
        }
        match &mut active {
            Some((ay, _, ax1)) if *ay == y => {
                *ax1 = (*ax1).max(x1);
            }
            _ => {
                if let Some(seg) = active.take() {
                    segments.push(seg);
                }
                active = Some((y, x0, x1));
            }
        }
    }
    if let Some(seg) = active {
        segments.push(seg);
    }
    segments
}

pub(crate) fn resolve_fence_language(tag: &str) -> Option<&'static str> {
    let token = tag
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()
        .unwrap_or("")
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if token.is_empty() {
        return None;
    }
    if let Some(spec) = syntax::language_spec(&token) {
        return Some(spec.id);
    }
    match token.as_str() {
        "rs" => Some("rust"),
        "js" | "mjs" | "cjs" | "jsx" => Some("javascript"),
        "ts" | "mts" | "cts" => Some("typescript"),
        "py" | "pyi" | "pyw" | "python3" => Some("python"),
        "sh" | "shell" | "zsh" | "fish" | "console" => Some("bash"),
        "yml" => Some("yaml"),
        "md" => Some("markdown"),
        "cs" | "c#" => Some("csharp"),
        "rb" => Some("ruby"),
        "ex" | "exs" => Some("elixir"),
        "htm" => Some("html"),
        "jsonc" => Some("json"),
        "patch" => Some("diff"),
        "makefile" | "mk" => Some("make"),
        "protobuf" => Some("proto"),
        "gql" => Some("graphql"),
        "golang" => Some("go"),
        "h" => Some("c"),
        _ => syntax::language_for_extension(&token).filter(|language| *language == "cpp"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct HighlightCacheKey {
    code_hash: u64,
    code_len: usize,
    lang: &'static str,
    appearance: Appearance,
}

thread_local! {
    static HIGHLIGHT_THEMES: RefCell<[Option<Arc<HighlightTheme>>; 11]> =
        const { RefCell::new([const { None }; 11]) };
    static CODE_RUN_CACHE: RefCell<Vec<(HighlightCacheKey, Vec<TextRun>)>> =
        const { RefCell::new(Vec::new()) };
}

fn active_highlight_theme() -> Arc<HighlightTheme> {
    let appearance = theme::appearance();
    HIGHLIGHT_THEMES.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot[appearance.index()]
            .get_or_insert_with(|| {
                let mut hl = if appearance.is_dark() {
                    HighlightTheme::default_dark()
                } else {
                    HighlightTheme::default_light()
                };
                Arc::make_mut(&mut hl).style.syntax = theme::syntax::colors();
                hl
            })
            .clone()
    })
}

fn highlight_code_runs(code: &str, lang: Option<&'static str>) -> Vec<TextRun> {
    let mut base = gpui::TextStyle::default().to_run(code.len());
    base.font = font(theme::mono());
    base.color = theme::bone().into();

    let Some(lang) = lang else {
        return vec![base];
    };
    if code.is_empty() {
        return Vec::new();
    }

    let mut hasher = DefaultHasher::new();
    code.hash(&mut hasher);
    let key = HighlightCacheKey {
        code_hash: hasher.finish(),
        code_len: code.len(),
        lang,
        appearance: theme::appearance(),
    };

    if let Some(cached) = CODE_RUN_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, runs)| runs.clone())
    }) {
        return cached;
    }

    let hl_theme = active_highlight_theme();
    let doc = DocumentHighlights::parse(code, lang);
    let spans = doc.styles(0..code.len(), &hl_theme);

    let mut runs = Vec::with_capacity(spans.len() * 2 + 1);
    let mut cursor = 0;
    for (span, style) in spans {
        let start = span.start.clamp(cursor, code.len());
        let end = span.end.clamp(start, code.len());
        if start > cursor {
            let mut gap = base.clone();
            gap.len = start - cursor;
            runs.push(gap);
        }
        if end > start {
            let mut run = base.clone();
            run.len = end - start;
            if let Some(color) = style.color {
                run.color = color;
            }
            if let Some(weight) = style.font_weight {
                run.font.weight = weight;
            }
            if let Some(font_style) = style.font_style {
                run.font.style = font_style;
            }
            runs.push(run);
            cursor = end;
        }
    }
    if cursor < code.len() {
        let mut tail = base;
        tail.len = code.len() - cursor;
        runs.push(tail);
    }

    CODE_RUN_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= CODE_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push((key, runs.clone()));
    });
    runs
}

#[derive(Default)]
struct Inline {
    plain: String,
    runs: Vec<TextRun>,
    links: Vec<(Range<usize>, String)>,
    code_ranges: Vec<Range<usize>>,
}

impl Inline {
    fn new(
        children: &[Node],
        title: bool,
        muted: bool,
        medium_weight: bool,
        family: SharedString,
    ) -> Self {
        let mut result = Self::default();
        let mut run = gpui::TextStyle::default().to_run(0);
        run.font = font(family);
        run.color = if muted {
            theme::ash().into()
        } else {
            theme::bone().into()
        };
        if medium_weight {
            run.font.weight = FontWeight::MEDIUM;
        }
        if title {
            run.font.weight = FontWeight::SEMIBOLD;
            run.color = theme::bone().into();
        }
        result.append(children, &run, muted);
        result
    }

    fn push(&mut self, text: &str, mut run: TextRun) {
        if !text.is_empty() {
            self.plain.push_str(text);
            run.len = text.len();
            self.runs.push(run);
        }
    }

    fn append(&mut self, children: &[Node], parent: &TextRun, muted: bool) {
        for node in children {
            let mut run = parent.clone();
            match node {
                Node::Text(text) => self.push(&text.value, run),
                Node::Break(_) => self.push("\n", run),
                Node::Strong(strong) => {
                    run.font.weight = FontWeight::SEMIBOLD;
                    if !muted && run.underline.is_none() {
                        run.color = theme::bone().into();
                    }
                    self.append(&strong.children, &run, muted);
                }
                Node::Emphasis(em) => {
                    run.font.style = FontStyle::Italic;
                    self.append(&em.children, &run, muted);
                }
                Node::Delete(del) => {
                    run.strikethrough = Some(gpui::StrikethroughStyle {
                        thickness: px(1.0),
                        color: None,
                    });
                    self.append(&del.children, &run, muted);
                }
                Node::InlineCode(code) => {
                    let start = self.plain.len();
                    run.font.family = theme::mono();
                    if !muted && run.underline.is_none() {
                        run.color = theme::bone().into();
                    }
                    self.push(&code.value, run);
                    if self.plain.len() > start {
                        self.code_ranges.push(start..self.plain.len());
                    }
                }
                Node::Link(link) => {
                    let start = self.plain.len();
                    run.color = theme::focus().into();
                    run.underline = Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(theme::tint(theme::focus(), 0.45).into()),
                        wavy: false,
                    });
                    self.append(&link.children, &run, muted);
                    if self.plain.len() > start {
                        self.links.push((start..self.plain.len(), link.url.clone()));
                    }
                }
                Node::Image(image) => self.push(&image.alt, run),
                _ => self.push(&node.to_string(), run),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_inline_spans(text: &str) -> Inline {
        let root = to_mdast(text, &ParseOptions::gfm()).unwrap();
        let Node::Paragraph(para) = &root.children().unwrap()[0] else {
            panic!("expected paragraph")
        };
        Inline::new(
            &para.children,
            false,
            false,
            false,
            AgentFont::defaults().family.clone(),
        )
    }

    #[test]
    fn body_font_uses_app_chrome_font_instead_of_system_fallback() {
        assert_eq!(BODY_FONT, chrome::CHROME_FONT);
        assert_ne!(BODY_FONT, "Segoe UI");
    }

    #[test]
    fn nested_emphasis_preserves_code_fonts_and_tracks_pill_ranges() {
        let inline = parse_inline_spans("**Run `cargo test`** then *verify*.");
        assert_eq!(inline.plain, "Run cargo test then verify.");
        let code = &inline.runs[1];
        assert_eq!(code.font.family, theme::mono());
        assert_eq!(code.font.weight, FontWeight::SEMIBOLD);
        assert!(code.background_color.is_none());
        assert_eq!(inline.code_ranges, vec![4..14]);
        assert_eq!(&inline.plain[inline.code_ranges[0].clone()], "cargo test");
        assert_eq!(
            inline.runs.iter().map(|r| r.len).sum::<usize>(),
            inline.plain.len()
        );
    }

    #[test]
    fn links_have_utf8_byte_ranges_without_exposing_file_urls() {
        let parsed = parse_inline_spans(
            "See **[`main.rs`](file:///C:/My%20App/src/main.rs#L4)** and [例](src/a(b).rs).",
        );
        assert_eq!(parsed.plain, "See main.rs and 例.");
        assert_eq!(parsed.links.len(), 2);
        assert_eq!(&parsed.plain[parsed.links[0].0.clone()], "main.rs");
        assert_eq!(&parsed.plain[parsed.links[1].0.clone()], "例");
        assert_eq!(parsed.links[1].1, "src/a(b).rs");
        assert_eq!(parsed.code_ranges, vec![4..11]);
    }

    #[test]
    fn literal_code_and_partial_links_are_preserved() {
        let parsed = parse_inline_spans("`[a](x)` and [b](file:///src");
        assert_eq!(parsed.plain, "[a](x) and [b](file:///src");
        assert!(parsed.links.is_empty());
        assert_eq!(parsed.code_ranges, vec![0..6]);
    }

    #[test]
    fn fence_language_aliases_and_syntax_highlighting_cover_full_code() {
        assert_eq!(resolve_fence_language("rs"), Some("rust"));
        assert_eq!(resolve_fence_language("TypeScript"), Some("typescript"));
        assert_eq!(resolve_fence_language("sh"), Some("bash"));
        assert_eq!(resolve_fence_language("yml"), Some("yaml"));
        assert_eq!(resolve_fence_language("C++"), Some("cpp"));
        assert_eq!(resolve_fence_language(".hpp"), Some("cpp"));
        assert_eq!(resolve_fence_language("cppm"), Some("cpp"));
        assert_eq!(resolve_fence_language("cmake"), Some("cmake"));
        assert_eq!(resolve_fence_language("unknown-lang"), None);

        let code = "fn main() {\n    let count = 42;\n}";
        let runs = highlight_code_runs(code, resolve_fence_language("rs"));
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), code.len());
        assert!(runs.len() > 1, "expected multiple syntax-highlighted runs");
        assert!(runs.iter().all(|r| r.font.family == theme::mono()));
    }

    #[test]
    fn table_model_sizes_proportionally_sorts_naturally_and_exports_md_csv() {
        let md = "\
| # | Module | Description | Latency | Status |
|---|--------|-------------|---------|--------|
| 10 | parser | Parses incoming JSON-RPC frames and normalizes tool payloads | 12.4ms | Pass |
| 2 | layout | Computes responsive proportional widths for Markdown tables | 3.1ms | Pending |
| 1 | theme | Resolves appearance tokens | 0.8ms | Failed |";
        let Node::Root(root) = to_mdast(md, &ParseOptions::gfm()).unwrap() else {
            panic!("expected root");
        };
        let Node::Table(table) = &root.children[0] else {
            panic!("expected table");
        };
        let model = TableModel::from_mdast(table);
        assert_eq!(model.cols, 5);
        assert!(model.col_numeric[0]);
        assert!(model.col_numeric[3]);
        assert!(!model.col_numeric[2]);
        assert_eq!(model.effective_align(0), AlignKind::Right);
        assert_eq!(model.effective_align(3), AlignKind::Right);

        // Proportional shares give Description substantially more room than `#`.
        let sizing = model.compute_column_sizing();
        assert!(
            sizing.shares[2] > sizing.shares[0] * 2.5,
            "shares {:?}",
            sizing.shares
        );

        // Natural numeric sort puts 1, 2, 10 in numeric order rather than 1, 10, 2.
        let asc = model.sorted_row_indices(Some(TableSort {
            col: 0,
            dir: TableSortDir::Asc,
        }));
        assert_eq!(asc, vec![2, 1, 0]);
        let desc = model.sorted_row_indices(Some(TableSort {
            col: 3,
            dir: TableSortDir::Desc,
        }));
        assert_eq!(desc, vec![0, 1, 2]);

        let csv = model.to_csv(&asc);
        assert!(csv.starts_with("#,Module,Description,Latency,Status\n1,theme,"));
        let exported_md = model.to_markdown(&asc);
        assert!(exported_md.contains("| 1 | theme |"));
    }

    #[test]
    fn callout_alerts_extract_kind_and_preserve_body() {
        let md = "> [!WARNING]\n> Keep **backups** before running `reset`.";
        let Node::Root(root) = to_mdast(md, &ParseOptions::gfm()).unwrap() else {
            panic!("expected root");
        };
        let Node::Blockquote(bq) = &root.children[0] else {
            panic!("expected blockquote");
        };
        let (kind, body) = extract_callout_alert(&bq.children).expect("expected alert");
        assert!(kind == CalloutKind::Warning);
        assert_eq!(body.len(), 1);
    }

    #[test]
    fn status_badges_and_numeric_cells_classify_cleanly() {
        assert!(classify_status_badge("Pass") == Some(StatusBadgeKind::Positive));
        assert!(classify_status_badge("✓ Done") == Some(StatusBadgeKind::Positive));
        assert!(classify_status_badge("Failed") == Some(StatusBadgeKind::Negative));
        assert!(classify_status_badge("In Progress") == Some(StatusBadgeKind::Caution));
        assert!(classify_status_badge("Long prose sentence here").is_none());

        assert!(is_numeric_cell("42"));
        assert!(is_numeric_cell("98.5%"));
        assert!(is_numeric_cell("+14"));
        assert!(is_numeric_cell("12.4ms"));
        assert!(is_numeric_cell("—"));
        assert!(!is_numeric_cell("Rust 2024"));
    }
}
