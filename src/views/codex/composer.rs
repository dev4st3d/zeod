//! Floating AGY-style composer card, `@` file picker, `/` commands, and anchored config menus.

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Corner, Div, ElementId, Focusable, FontWeight,
    IntoElement, KeyDownEvent, MouseButton, Pixels, SharedString, Stateful, Window, anchored,
    deferred, div, point, prelude::*, px,
};
use gpui_component::input::{self, Input};

use super::catalog::LoadState;
use super::{CodexPane, ComposerMenu, Connection, Status};
use crate::services::codex::{CodexAccess, CodexApprovalPolicy};
use crate::theme::{self, terminal_manager as chrome};
use crate::views::agy::state::{AutocompleteState, format_tokens};
use crate::views::controls::{FocusVisible, check_mark, detail_text, icon_svg, text_tooltip};

const LOCAL_COMMANDS: &[(&str, &str)] = &[
    ("new", "Start a fresh Codex conversation"),
    ("history", "Browse and search project conversations"),
    ("access", "Switch between read-only and workspace write"),
    ("tools", "Browse capabilities and skills"),
    ("refresh", "Refresh Codex models and project history"),
];

pub(super) fn filtered_commands(query: &str) -> Vec<(&'static str, &'static str)> {
    let q = query.trim().to_ascii_lowercase();
    LOCAL_COMMANDS
        .iter()
        .copied()
        .filter(|(name, desc)| {
            q.is_empty() || name.contains(&q) || desc.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

impl CodexPane {
    pub(super) fn render_composer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let font = crate::services::terminal_font::AgentFont::global(cx).clone();
        let working = self.is_working();
        let stopping = self
            .turns
            .last()
            .is_some_and(|t| t.status == Status::Stopping);
        let has_content = self.composer_has_text || !self.attachments.is_empty();
        let can_send = if working {
            has_content
        } else {
            self.connection == Connection::Ready
                && self.catalog.pending.is_none()
                && self.catalog.can_send()
                && has_content
        };
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let border_color = if focused {
            theme::tint(theme::focus(), 0.65)
        } else {
            theme::tint(theme::edge(), 0.72)
        };
        let queue_count = self.queued.len();
        let workspace_name = self
            .workspace
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.workspace.to_string_lossy().into_owned());
        let branch = self.git_branch.clone();

        let usage_text = (self.usage.used > 0).then(|| {
            if self.usage.size > 0 {
                format!(
                    "{} / {}",
                    format_tokens(self.usage.used),
                    format_tokens(self.usage.size)
                )
            } else {
                format_tokens(self.usage.used)
            }
        });

        let status_hint = if working {
            if queue_count > 0 {
                Some(format!("{queue_count} queued · Esc to stop"))
            } else {
                Some("Esc to stop".to_owned())
            }
        } else if self.demo {
            Some("Simulated transcript · No network requests".to_owned())
        } else if self.restarted && self.connection == Connection::Ready {
            Some("New connection · Earlier messages shown for reference".to_owned())
        } else if self.catalog.resumed {
            Some("Saved conversation · Enter to continue".to_owned())
        } else {
            None
        };

        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex_1()
                    .max_w(px(868.0))
                    .min_w_0()
                    .px(px(24.0))
                    .pb(px(12.0))
                    .pt(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .relative()
                    .when_some(self.render_autocomplete_popup(cx), |el, popup| {
                        el.child(
                            div()
                                .absolute()
                                .left(px(24.0))
                                .right(px(24.0))
                                .bottom(gpui::relative(1.0))
                                .child(popup),
                        )
                    })
                    .child(
                        div()
                            .id("codex-composer")
                            .debug_selector(|| "codex-composer".into())
                            .w_full()
                            .rounded(px(16.0))
                            .bg(theme::panel_lift())
                            .border_1()
                            .border_color(border_color)
                            .shadow_sm()
                            .px(px(15.0))
                            .pt(px(12.0))
                            .pb(px(9.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .when(!self.attachments.is_empty(), |card| {
                                card.child(self.render_attachments(&self.attachments, None, cx))
                            })
                            .child(
                                div()
                                    .w_full()
                                    .debug_selector(|| "codex-prompt".into())
                                    .min_w_0()
                                    .min_h(px(38.0))
                                    .cursor_text()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|v, _, w, cx| v.focus(w, cx)),
                                    )
                                    .capture_action(cx.listener(|v, _: &input::Paste, _, cx| {
                                        if v.try_paste_clipboard_image(cx) {
                                            cx.stop_propagation();
                                            cx.notify();
                                        }
                                    }))
                                    .capture_action(cx.listener(|v, e: &input::Enter, w, cx| {
                                        if !e.secondary {
                                            v.composer_key("enter", w, cx);
                                        }
                                    }))
                                    .capture_action(cx.listener(|v, _: &input::Escape, w, cx| {
                                        v.composer_key("escape", w, cx);
                                    }))
                                    .capture_action(cx.listener(|v, _: &input::MoveUp, w, cx| {
                                        v.composer_key("up", w, cx);
                                    }))
                                    .capture_action(cx.listener(|v, _: &input::MoveDown, w, cx| {
                                        v.composer_key("down", w, cx);
                                    }))
                                    .capture_action(cx.listener(
                                        |v, _: &input::IndentInline, w, cx| {
                                            v.composer_key("tab", w, cx);
                                        },
                                    ))
                                    .capture_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                                        let m = e.keystroke.modifiers;
                                        if e.keystroke.key == "enter"
                                            && m.shift
                                            && !m.control
                                            && !m.alt
                                            && !m.platform
                                        {
                                            cx.stop_propagation();
                                            v.input
                                                .update(cx, |input, cx| input.replace("\n", w, cx));
                                        }
                                    }))
                                    .child(
                                        Input::new(&self.input)
                                            .appearance(false)
                                            .bordered(false)
                                            .px_0()
                                            .py_0()
                                            .font_family(font.family.clone())
                                            .text_size(px(font.size))
                                            .line_height(px(font.line_height_px()))
                                            .text_color(theme::bone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .pt(px(2.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .min_w_0()
                                            .flex_1()
                                            .flex_wrap()
                                            .gap(px(3.0))
                                            .children(
                                                [
                                                    ComposerMenu::AddContext,
                                                    ComposerMenu::Access,
                                                    ComposerMenu::Model,
                                                    ComposerMenu::Effort,
                                                ]
                                                .into_iter()
                                                .map(|kind| self.menu_trigger(kind, window, cx)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .flex_shrink_0()
                                            .when_some(usage_text, |row, usage| {
                                                row.child(
                                                    div()
                                                        .pr(px(2.0))
                                                        .font_family(theme::mono())
                                                        .text_size(px(10.5))
                                                        .text_color(theme::git_ignored())
                                                        .child(usage),
                                                )
                                            })
                                            .when(working && has_content, |row| {
                                                row.child(self.render_queue_btn(cx))
                                            })
                                            .child(if working {
                                                self.render_stop_btn(stopping, cx)
                                                    .into_any_element()
                                            } else {
                                                self.render_send_btn(can_send, cx)
                                                    .into_any_element()
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(footer_meta("icons/folder.svg", workspace_name))
                                    .when_some(branch, |row, b| {
                                        row.child(footer_meta("icons/branch.svg", b))
                                    }),
                            )
                            .when_some(status_hint, |row, hint| {
                                row.child(
                                    detail_text(hint)
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme::git_ignored()),
                                )
                            }),
                    ),
            )
    }

    fn menu_trigger(&self, kind: ComposerMenu, window: &Window, cx: &mut Context<Self>) -> Div {
        let open = self.composer_menu == Some(kind);
        let ready = !self.is_working()
            && self.connection == Connection::Ready
            && self.catalog.pending.is_none();
        let button = match kind {
            ComposerMenu::AddContext => div()
                .id("codex-add-context")
                .debug_selector(|| "codex-add-context".into())
                .size(px(28.0))
                .rounded(px(8.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tab_index(0)
                .when(open, |el| el.bg(theme::selection()))
                .hover(|s| s.bg(theme::panel_hover()))
                .focus_visible(|s| s.border_1().border_color(theme::focus()))
                .tooltip(text_tooltip("Attach file or image (@ · Ctrl+V)"))
                .on_click(
                    cx.listener(|v, _, _, cx| v.toggle_composer_menu(ComposerMenu::AddContext, cx)),
                )
                .child(icon_svg(
                    "icons/plus.svg",
                    13.5,
                    if open { theme::bone() } else { theme::ash() },
                )),
            ComposerMenu::Access | ComposerMenu::Model | ComposerMenu::Effort => {
                let writable = self.access == CodexAccess::WorkspaceWrite;
                let (id, label, tip, enabled): (&'static str, SharedString, SharedString, bool) =
                    match kind {
                        ComposerMenu::Access => (
                            "codex-access",
                            match (writable, self.approval_policy == CodexApprovalPolicy::Auto) {
                                (true, true) => "Workspace write · Auto".into(),
                                (false, true) => "Read-only · Auto".into(),
                                (true, false) => "Workspace write".into(),
                                (false, false) => "Read-only".into(),
                            },
                            format!("Workspace access · {}", self.approval_policy.label()).into(),
                            true,
                        ),
                        ComposerMenu::Model => (
                            "codex-model",
                            self.catalog.model_caption(),
                            "Model".into(),
                            ready,
                        ),
                        ComposerMenu::Effort => (
                            "codex-effort",
                            self.catalog.effort_caption(),
                            "Reasoning effort".into(),
                            ready && !self.catalog.efforts().is_empty(),
                        ),
                        ComposerMenu::AddContext => unreachable!(),
                    };
                composer_chip(id, open, enabled)
                    .debug_selector(|| id.to_owned())
                    .tooltip(text_tooltip(tip))
                    .when(enabled, |el| {
                        el.on_click(
                            cx.listener(move |v, _, _, cx| v.toggle_composer_menu(kind, cx)),
                        )
                    })
                    .when(kind == ComposerMenu::Access, |el| {
                        let color = if writable {
                            theme::modified()
                        } else if open {
                            theme::bone()
                        } else {
                            theme::git_ignored()
                        };
                        el.child(icon_svg("icons/shield.svg", 12.0, color))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(184.0))
                            .truncate()
                            .when(kind == ComposerMenu::Access && writable, |el| {
                                el.text_color(theme::modified())
                            })
                            .child(label),
                    )
                    .child(icon_svg(
                        if open {
                            "icons/chevron-up.svg"
                        } else {
                            "icons/chevron-down.svg"
                        },
                        10.5,
                        theme::git_ignored(),
                    ))
            }
        };

        div()
            .relative()
            .min_w_0()
            .max_w_full()
            .child(button)
            .when(open, |el| {
                let right = kind == ComposerMenu::Effort;
                let popup = anchored()
                    .anchor(if right {
                        Corner::BottomRight
                    } else {
                        Corner::BottomLeft
                    })
                    .offset(point(px(0.0), px(-6.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(self.render_composer_menu(kind, window, cx));
                el.on_children_prepainted(cx.processor(|v, bounds: Vec<Bounds<Pixels>>, _, _| {
                    v.menu_trigger = bounds.first().copied();
                }))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .map(|pos| if right { pos.right_0() } else { pos.left_0() })
                        .child(deferred(popup).with_priority(1)),
                )
            })
    }

    fn render_send_btn(&self, enabled: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let base = div()
            .id("codex-send")
            .debug_selector(|| "codex-send".into())
            .size(px(30.0))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .tooltip(text_tooltip("Send (Enter)"));
        if enabled {
            base.bg(theme::focus())
                .cursor_pointer()
                .tab_index(0)
                .hover(|s| s.bg(theme::accent_hover()))
                .active(|s| s.bg(theme::accent_pressed()))
                .focus_visible(|s| s.border_1().border_color(theme::bone()))
                .on_click(cx.listener(|v, _, w, cx| v.submit_composer(w, cx)))
                .child(icon_svg("icons/arrow-up.svg", 14.5, theme::on_accent()))
        } else {
            base.bg(theme::tint(theme::edge(), 0.45)).child(icon_svg(
                "icons/arrow-up.svg",
                14.5,
                theme::git_ignored(),
            ))
        }
    }

    fn render_queue_btn(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("codex-queue-btn")
            .h(px(28.0))
            .px(px(10.0))
            .rounded_full()
            .bg(theme::floor())
            .border_1()
            .border_color(theme::edge())
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_pointer()
            .tab_index(0)
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::bone())
            .hover(|s| s.bg(theme::panel_hover()))
            .focus_visible(|s| s.border_color(theme::focus()))
            .on_click(cx.listener(|v, _, w, cx| v.submit_composer(w, cx)))
            .child("Queue")
            .child(icon_svg("icons/arrow-up.svg", 11.0, theme::ash()))
    }

    fn render_stop_btn(&self, stopping: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("codex-stop")
            .debug_selector(|| "codex-stop".into())
            .size(px(30.0))
            .rounded_full()
            .bg(theme::selection())
            .border_1()
            .border_color(theme::edge())
            .flex()
            .items_center()
            .justify_center()
            .when(stopping, |el| el.opacity(0.45))
            .when(!stopping, |el| {
                el.cursor_pointer()
                    .tab_index(0)
                    .hover(|s| s.bg(theme::panel_hover()))
                    .focus_visible(|s| s.border_color(theme::focus()))
                    .on_click(cx.listener(|v, _, _, cx| v.interrupt(cx)))
            })
            .tooltip(text_tooltip(if stopping {
                "Stopping…"
            } else {
                "Stop (Esc)"
            }))
            .child(icon_svg("icons/stop-square.svg", 12.0, theme::bone()))
    }

    fn render_autocomplete_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.autocomplete.as_ref()? {
            AutocompleteState::Files {
                results,
                selected,
                loading,
                ..
            } => {
                let header = div()
                    .h(px(30.0))
                    .px(px(10.0))
                    .border_b_1()
                    .border_color(theme::edge_soft())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(12.5))
                            .text_color(theme::bone())
                            .child("Add a file"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(keycap_hint("Navigate", "↑↓"))
                            .child(keycap_hint("Select", "Enter"))
                            .child(keycap_hint("Dismiss", "Esc")),
                    );

                let body: AnyElement = if *loading && results.is_empty() {
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.0))
                        .text_color(theme::ash())
                        .child("Searching workspace files…")
                        .into_any_element()
                } else if results.is_empty() {
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.0))
                        .text_color(theme::ash())
                        .child("No matching files in this project")
                        .into_any_element()
                } else {
                    div()
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(results.iter().enumerate().map(|(i, cand)| {
                            let is_sel = i == *selected;
                            div()
                                .id(("codex-file-pick", i))
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(5.0))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .when(is_sel, |r| r.bg(theme::selection()))
                                .when(!is_sel, |r| r.hover(|s| s.bg(theme::panel_hover())))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.accept_file_candidate(i, w, cx);
                                }))
                                .child(icon_svg(
                                    if crate::services::project_files::is_image_path(&cand.path) {
                                        "icons/image.svg"
                                    } else {
                                        "icons/file.svg"
                                    },
                                    13.0,
                                    if is_sel { theme::focus() } else { theme::ash() },
                                ))
                                .child(
                                    div()
                                        .font_family(theme::mono())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(12.0))
                                        .text_color(theme::bone())
                                        .min_w_0()
                                        .truncate()
                                        .child(cand.filename.clone()),
                                )
                                .when(!cand.directory.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(theme::mono())
                                            .text_size(px(11.5))
                                            .text_color(theme::git_ignored())
                                            .child(cand.directory.clone()),
                                    )
                                })
                        }))
                        .into_any_element()
                };

                Some(
                    div()
                        .id("codex-file-picker")
                        .w(px(440.0))
                        .max_w_full()
                        .occlude()
                        .mx_auto()
                        .rounded(px(10.0))
                        .bg(theme::panel_lift())
                        .border_1()
                        .border_color(theme::edge())
                        .shadow_md()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(body)
                        .into_any_element(),
                )
            }
            AutocompleteState::Commands {
                query, selected, ..
            } => {
                let matches = filtered_commands(query);
                let header = div()
                    .h(px(30.0))
                    .px(px(10.0))
                    .border_b_1()
                    .border_color(theme::edge_soft())
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(12.5))
                            .text_color(theme::bone())
                            .child("Slash commands"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(keycap_hint("Select", "Enter"))
                            .child(keycap_hint("Dismiss", "Esc")),
                    );

                let rows: Vec<AnyElement> = if matches.is_empty() {
                    vec![
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .text_size(px(12.0))
                            .text_color(theme::ash())
                            .child("No matching slash commands")
                            .into_any_element(),
                    ]
                } else {
                    matches
                        .into_iter()
                        .enumerate()
                        .map(|(i, (name, desc))| {
                            let is_sel = i == *selected;
                            div()
                                .id(("codex-cmd-pick", i))
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .cursor_pointer()
                                .when(is_sel, |r| r.bg(theme::selection()))
                                .when(!is_sel, |r| r.hover(|s| s.bg(theme::panel_hover())))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.accept_command_candidate(name, w, cx);
                                }))
                                .child(
                                    div()
                                        .font_family(theme::mono())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(12.0))
                                        .text_color(theme::focus())
                                        .flex_shrink_0()
                                        .child(format!("/{name}")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(theme::ash())
                                        .child(desc),
                                )
                                .into_any_element()
                        })
                        .collect()
                };

                Some(
                    div()
                        .id("codex-cmd-picker")
                        .w(px(520.0))
                        .max_w_full()
                        .occlude()
                        .mx_auto()
                        .rounded(px(10.0))
                        .bg(theme::panel_lift())
                        .border_1()
                        .border_color(theme::edge())
                        .shadow_md()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(
                            div()
                                .p(px(4.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .children(rows),
                        )
                        .into_any_element(),
                )
            }
        }
    }

    fn render_composer_menu(
        &self,
        kind: ComposerMenu,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let width = match kind {
            ComposerMenu::AddContext => 260.0,
            ComposerMenu::Access => 304.0,
            ComposerMenu::Model => 272.0,
            ComposerMenu::Effort => 210.0,
        };
        let viewport = window.viewport_size();
        let content: AnyElement = match kind {
            ComposerMenu::AddContext => div()
                .w_full()
                .p(px(4.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(menu_action_row(
                    "codex-ctx-file",
                    "icons/file-code.svg",
                    "Attach file…",
                    Some("@"),
                    cx.listener(|v, _, w, cx| {
                        v.composer_menu = None;
                        v.pick_context_files(false, w, cx);
                    }),
                ))
                .child(menu_action_row(
                    "codex-ctx-image",
                    "icons/image.svg",
                    "Attach image…",
                    Some("PNG/JPG"),
                    cx.listener(|v, _, w, cx| {
                        v.composer_menu = None;
                        v.pick_context_files(true, w, cx);
                    }),
                ))
                .child(menu_action_row(
                    "codex-ctx-capabilities",
                    "icons/terminal.svg",
                    "Capabilities…",
                    Some("/tools"),
                    cx.listener(|v, _, w, cx| {
                        v.open_capabilities(crate::services::capabilities::Page::Mcp, w, cx)
                    }),
                ))
                .child(menu_action_row(
                    "codex-ctx-handoff",
                    "icons/terminal.svg",
                    "Draft in AGY…",
                    None,
                    cx.listener(|v, _, _, cx| v.handoff(cx)),
                ))
                .child(menu_action_row(
                    "codex-ctx-paste",
                    "icons/paperclip.svg",
                    "Paste clipboard image",
                    Some("Ctrl+V"),
                    cx.listener(|v, _, w, cx| {
                        v.focus(w, cx);
                        v.composer_menu = None;
                        if !v.try_paste_clipboard_image(cx) {
                            v.banner_notice =
                                Some("No image is currently on the clipboard.".into());
                        }
                        cx.notify();
                    }),
                ))
                .into_any_element(),
            ComposerMenu::Access => {
                let can_change = self.can_change_access();
                let options = [
                    (
                        CodexAccess::ReadOnly,
                        "Read-only",
                        "Inspect files and answer questions without modifying this workspace.",
                    ),
                    (
                        CodexAccess::WorkspaceWrite,
                        "Workspace write",
                        "Allow edits in this workspace for this chat.",
                    ),
                ];
                let approval_options = [
                    (
                        CodexApprovalPolicy::OnRequest,
                        "Ask when needed",
                        "Prompt when a command, file edit, or network call needs approval.",
                    ),
                    (
                        CodexApprovalPolicy::Auto,
                        "Auto",
                        "Codex can approve or deny requests automatically after reviewing risk.",
                    ),
                    (
                        CodexApprovalPolicy::Untrusted,
                        "Ask every time",
                        "Prompt before running untrusted commands or workspace edits.",
                    ),
                    (
                        CodexApprovalPolicy::Never,
                        "Never ask",
                        "Auto-decline elevated requests instead of prompting.",
                    ),
                ];
                let can_change_policy = !self.demo && !self.is_working();
                div()
                    .w_full()
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        detail_text("Workspace access")
                            .px(px(9.0))
                            .py(px(5.0))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .children(
                        options
                            .into_iter()
                            .enumerate()
                            .map(|(i, (mode, name, desc))| {
                                let active = self.access == mode;
                                div()
                                    .id(("codex-access-opt", i))
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_start()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .when(active, |r| r.bg(theme::selection()))
                                    .when(!can_change && !active, |r| r.opacity(0.45))
                                    .when(can_change, |r| {
                                        r.tab_index(0)
                                            .cursor_pointer()
                                            .focus_visible(|s| s.bg(theme::selection()))
                                            .when(!active, |el| {
                                                el.hover(|s| s.bg(theme::panel_hover()))
                                            })
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                v.composer_menu = None;
                                                v.set_access(mode, w, cx);
                                            }))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::bone())
                                                    .child(name),
                                            )
                                            .child(
                                                detail_text(desc).text_color(theme::git_ignored()),
                                            ),
                                    )
                                    .when(active, |r| r.child(check_mark()))
                            }),
                    )
                    .child(div().h(px(1.0)).my(px(2.0)).bg(theme::edge_soft()))
                    .child(
                        detail_text("Approval prompts")
                            .px(px(9.0))
                            .py(px(5.0))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .children(approval_options.into_iter().enumerate().map(
                        |(i, (policy, name, desc))| {
                            let active = self.approval_policy == policy;
                            div()
                                .id(("codex-policy-opt", i))
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .flex()
                                .items_start()
                                .justify_between()
                                .gap(px(8.0))
                                .when(active, |r| r.bg(theme::selection()))
                                .when(!can_change_policy && !active, |r| r.opacity(0.45))
                                .when(can_change_policy, |r| {
                                    r.tab_index(0)
                                        .cursor_pointer()
                                        .focus_visible(|s| s.bg(theme::selection()))
                                        .when(!active, |el| {
                                            el.hover(|s| s.bg(theme::panel_hover()))
                                        })
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.composer_menu = None;
                                            v.set_approval_policy(policy, cx);
                                        }))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::bone())
                                                .child(name),
                                        )
                                        .child(detail_text(desc).text_color(theme::git_ignored())),
                                )
                                .when(active, |r| r.child(check_mark()))
                        },
                    ))
                    .when(!can_change, |col| {
                        let note = if self.demo {
                            "Offline demo sessions stay read-only without prompts."
                        } else {
                            "Start a new chat to change workspace access."
                        };
                        col.child(div().h(px(1.0)).my(px(2.0)).bg(theme::edge_soft()))
                            .child(detail_text(note).px(px(9.0)).py(px(4.0)))
                    })
                    .into_any_element()
            }
            ComposerMenu::Model => {
                let mut col = div()
                    .w_full()
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        detail_text("Model")
                            .px(px(9.0))
                            .py(px(5.0))
                            .font_weight(FontWeight::MEDIUM),
                    );
                match &self.catalog.models_state {
                    LoadState::Loading => {
                        col = col.child(detail_text("Loading models…").p(px(9.0)));
                    }
                    LoadState::Failed(error) => {
                        col = col.child(
                            detail_text(error.clone())
                                .text_color(theme::error())
                                .p(px(9.0)),
                        );
                    }
                    LoadState::Ready => {}
                }
                if !matches!(self.catalog.models_state, LoadState::Loading) {
                    let cli_default_active = self.catalog.selection.model.is_none();
                    col = col.child(choice_row(
                        "codex-model-default",
                        "CLI default",
                        cli_default_active,
                        cx.listener(|v, _, _, cx| {
                            v.composer_menu = None;
                            if !v.is_working() {
                                v.catalog.select_model(None);
                                cx.notify();
                            }
                        }),
                    ));
                    for (i, model) in self.catalog.models.iter().enumerate() {
                        let id = model.id.clone();
                        let active =
                            self.catalog.selection.model.as_deref() == Some(model.id.as_str());
                        let label = if model.is_default {
                            format!("{} · Default", model.label)
                        } else {
                            model.label.clone()
                        };
                        col = col.child(choice_row(
                            ("codex-model-choice", i),
                            label,
                            active,
                            cx.listener(move |v, _, _, cx| {
                                v.composer_menu = None;
                                if !v.is_working() {
                                    v.catalog.select_model(Some(id.clone()));
                                    cx.notify();
                                }
                            }),
                        ));
                    }
                }
                col.child(div().h(px(1.0)).my(px(2.0)).bg(theme::edge_soft()))
                    .child(menu_action_row(
                        "codex-model-refresh",
                        "icons/refresh.svg",
                        "Refresh models",
                        None,
                        cx.listener(|v, _, _, cx| {
                            v.composer_menu = None;
                            v.refresh_models(cx);
                        }),
                    ))
                    .into_any_element()
            }
            ComposerMenu::Effort => {
                let efforts = self.catalog.efforts();
                let default_effort = self
                    .catalog
                    .selected_model()
                    .and_then(|m| m.default_effort.as_deref());
                div()
                    .w_full()
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        detail_text("Reasoning effort")
                            .px(px(9.0))
                            .py(px(5.0))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .when(efforts.is_empty(), |el| {
                        el.child(
                            detail_text("No effort levels available for this model.").p(px(9.0)),
                        )
                    })
                    .children(efforts.iter().enumerate().map(|(i, effort)| {
                        let id = effort.id.clone();
                        let active = self.catalog.selection.effort.as_deref() == Some(id.as_str());
                        let caption = if default_effort == Some(id.as_str()) {
                            format!("{} · Default", effort.label)
                        } else {
                            effort.label.clone()
                        };
                        choice_row(
                            ("codex-effort-choice", i),
                            caption,
                            active,
                            cx.listener(move |v, _, _, cx| {
                                v.composer_menu = None;
                                if !v.is_working() && v.catalog.efforts().iter().any(|e| e.id == id)
                                {
                                    v.catalog.selection.effort = Some(id.clone());
                                    cx.notify();
                                }
                            }),
                        )
                    }))
                    .into_any_element()
            }
        };

        div()
            .id(("codex-composer-menu", kind as usize))
            .debug_selector(|| "codex-menu".into())
            .occlude()
            .tab_group()
            .w(px(width).min(viewport.width - px(24.0)))
            .max_h(px(324.0).min((viewport.height - px(110.0)).max(px(80.0))))
            .overflow_y_scroll()
            .rounded(px(10.0))
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge())
            .shadow_md()
            .on_mouse_down_out(cx.listener(|v, e: &gpui::MouseDownEvent, _, cx| {
                if !v.menu_trigger.is_some_and(|b| b.contains(&e.position)) {
                    v.composer_menu = None;
                    cx.notify();
                }
            }))
            .child(content)
    }

    fn composer_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ac) = &mut self.autocomplete {
            match key {
                "up" => {
                    match ac {
                        AutocompleteState::Files { selected, .. }
                        | AutocompleteState::Commands { selected, .. } => {
                            *selected = selected.saturating_sub(1);
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" => {
                    let len = match ac {
                        AutocompleteState::Files { results, .. } => results.len(),
                        AutocompleteState::Commands { query, .. } => filtered_commands(query).len(),
                    };
                    if let Some(ac) = &mut self.autocomplete
                        && len > 0
                    {
                        match ac {
                            AutocompleteState::Files { selected, .. }
                            | AutocompleteState::Commands { selected, .. } => {
                                *selected = (*selected + 1).min(len - 1);
                            }
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" | "tab" => {
                    cx.stop_propagation();
                    self.accept_selected_autocomplete(w, cx);
                    return;
                }
                "escape" => {
                    self.autocomplete = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        if key == "escape" {
            if self.composer_menu.take().is_some() {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.is_working() {
                cx.stop_propagation();
                self.interrupt(cx);
                return;
            }
        }

        if key == "enter" {
            cx.stop_propagation();
            self.submit_composer(w, cx);
        }
    }
}

fn composer_chip(id: &'static str, active: bool, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .font_family(chrome::CHROME_FONT)
        .text_size(px(12.0))
        .text_color(if active { theme::bone() } else { theme::ash() })
        .when(active, |el| el.bg(theme::selection()))
        .when(!enabled, |el| el.opacity(0.45))
        .when(enabled, |el| {
            el.cursor_pointer()
                .tab_index(0)
                .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                .focus_visible(|s| s.border_1().border_color(theme::focus()))
        })
}

fn choice_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .w_full()
        .min_h(px(30.0))
        .py(px(5.0))
        .px(px(9.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .when(active, |r| {
            r.bg(theme::selection()).font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |r| r.hover(|s| s.bg(theme::panel_hover())))
        .focus_visible(|s| s.border_1().border_color(theme::focus()))
        .on_click(on_click)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.5))
                .line_height(px(18.0))
                .text_color(theme::bone())
                .child(label.into()),
        )
        .when(active, |r| r.child(check_mark()))
}

fn menu_action_row(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus_visible(|s| s.bg(theme::selection()))
        .h(px(30.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(theme::bone())
        .hover(|s| s.bg(theme::panel_hover()))
        .on_click(on_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon_svg(icon, 13.0, theme::ash()))
                .child(label.into()),
        )
        .when_some(shortcut, |r, s| {
            r.child(
                detail_text(s)
                    .font_family(theme::mono())
                    .text_color(theme::git_ignored()),
            )
        })
}

fn keycap_hint(label: &'static str, key: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(detail_text(label).text_color(theme::git_ignored()))
        .child(
            div()
                .px(px(5.0))
                .h(px(18.0))
                .rounded(px(4.0))
                .bg(theme::floor())
                .border_1()
                .border_color(theme::edge())
                .flex()
                .items_center()
                .font_family(theme::mono())
                .text_size(px(10.5))
                .text_color(theme::ash())
                .child(key),
        )
}

fn footer_meta(icon: &'static str, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .child(icon_svg(icon, 11.0, theme::git_ignored()))
        .child(detail_text(text).text_color(theme::git_ignored()))
}
