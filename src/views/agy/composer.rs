//! Composer card, `@` file picker, `/` slash command picker, attachments, and config menus.

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Corner, Div, ElementId, Focusable, FontWeight,
    IntoElement, KeyDownEvent, MouseButton, Pixels, SharedString, Stateful, Window, anchored,
    deferred, div, point, prelude::*, px,
};
use gpui_component::input::{self, Input};

use super::AgyPane;
use super::state::{AutocompleteState, ComposerMenu, RightPopover, format_tokens};
use crate::theme::{self, terminal_manager as chrome};
use crate::views::controls::{FocusVisible, check_mark, detail_text, icon_svg, text_tooltip};

impl AgyPane {
    pub(super) fn render_composer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let font = crate::services::terminal_font::AgentFont::global(cx).clone();
        let working = self.s.is_working();
        let can_send = self.s.composer_has_text || !self.s.attachments.is_empty();
        let focused = self
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let border_color = if focused {
            theme::tint(theme::focus(), 0.65)
        } else {
            theme::tint(theme::edge(), 0.72)
        };
        let queue_count = self.s.queued.len();
        let workspace_name = self
            .workspace
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.workspace.to_string_lossy().into_owned());
        let branch = self.git_branch.clone();

        let usage_text = (self.s.usage.size > 0 && self.s.usage.used > 0).then(|| {
            format!(
                "{} / {}",
                format_tokens(self.s.usage.used),
                format_tokens(self.s.usage.size)
            )
        });

        let status_hint = if working {
            if queue_count > 0 {
                Some(format!("{queue_count} queued · Esc to stop"))
            } else {
                Some("Esc to stop".to_owned())
            }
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
                            .id("agy-composer-card")
                            .debug_selector(|| "agy-composer".into())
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
                            .when(!self.s.attachments.is_empty(), |card| {
                                card.child(self.render_attachments(&self.s.attachments, None, cx))
                            })
                            .child(
                                div()
                                    .w_full()
                                    .debug_selector(|| "agy-prompt".into())
                                    .min_w_0()
                                    .min_h(px(38.0))
                                    .cursor_text()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|v, _, w, cx| v.focus(w, cx)),
                                    )
                                    // GPUI dispatches bound input actions before raw key events.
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
                                        v.composer_key("escape", w, cx)
                                    }))
                                    .capture_action(cx.listener(|v, _: &input::MoveUp, w, cx| {
                                        v.composer_key("up", w, cx)
                                    }))
                                    .capture_action(cx.listener(|v, _: &input::MoveDown, w, cx| {
                                        v.composer_key("down", w, cx)
                                    }))
                                    .capture_action(cx.listener(
                                        |v, _: &input::IndentInline, w, cx| {
                                            v.composer_key("tab", w, cx)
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
                                            v.composer_input
                                                .update(cx, |input, cx| input.replace("\n", w, cx));
                                        }
                                    }))
                                    .child(
                                        Input::new(&self.composer_input)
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
                                                    ComposerMenu::Mode,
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
                                            .when(working && can_send, |row| {
                                                row.child(self.render_queue_btn(cx))
                                            })
                                            .child(if working {
                                                self.render_stop_btn(cx).into_any_element()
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
        let open = self.s.composer_menu == Some(kind);
        let button = match kind {
            ComposerMenu::AddContext => div()
                .id("agy-add-context")
                .debug_selector(|| "agy-add-context".into())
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
            ComposerMenu::Mode | ComposerMenu::Model | ComposerMenu::Effort => {
                let (id, label, tip) = match kind {
                    ComposerMenu::Mode => ("agy-mode-btn", self.s.mode_label(), "Execution mode"),
                    ComposerMenu::Model => ("agy-model-btn", self.s.model_label(), "Model"),
                    ComposerMenu::Effort => {
                        ("agy-effort-btn", self.s.effort_label(), "Thinking effort")
                    }
                    ComposerMenu::AddContext => unreachable!(),
                };
                composer_chip(id, open)
                    .debug_selector(|| id.to_owned())
                    .tooltip(text_tooltip(tip))
                    .on_click(cx.listener(move |v, _, _, cx| v.toggle_composer_menu(kind, cx)))
                    .when(kind == ComposerMenu::Mode, |el| {
                        let color = if self.s.settings.skip_permissions {
                            theme::error()
                        } else if open {
                            theme::bone()
                        } else {
                            theme::git_ignored()
                        };
                        el.child(icon_svg("icons/shield.svg", 12.0, color))
                    })
                    .child(div().min_w_0().max_w(px(184.0)).truncate().child(label))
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
            .id("agy-send-btn")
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
            .id("agy-queue-btn")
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

    fn render_stop_btn(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("agy-stop-btn")
            .size(px(30.0))
            .rounded_full()
            .bg(theme::selection())
            .border_1()
            .border_color(theme::edge())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .tab_index(0)
            .tooltip(text_tooltip("Stop (Esc)"))
            .hover(|s| s.bg(theme::panel_hover()))
            .focus_visible(|s| s.border_color(theme::focus()))
            .on_click(cx.listener(|v, _, _, cx| v.cancel_active_turn(cx)))
            .child(icon_svg("icons/stop-square.svg", 12.0, theme::bone()))
    }

    fn render_autocomplete_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.s.autocomplete.as_ref()? {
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
                                .id(("agy-file-pick", i))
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
                        .id("agy-file-picker")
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
                let matches = self.s.filtered_commands(query);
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
                            .child("Slash commands & skills"),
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
                        .map(|(i, cmd)| {
                            let is_sel = i == *selected;
                            let cmd_name = cmd.name.clone();
                            let desc = cmd.description.clone();
                            div()
                                .id(("agy-cmd-pick", i))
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
                                    v.accept_command_candidate(&cmd_name, w, cx);
                                }))
                                .child(
                                    div()
                                        .font_family(theme::mono())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(12.0))
                                        .text_color(theme::focus())
                                        .flex_shrink_0()
                                        .child(format!("/{}", cmd.name)),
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
                        .id("agy-cmd-picker")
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
            ComposerMenu::AddContext => 268.0,
            ComposerMenu::Mode => 304.0,
            ComposerMenu::Model => 264.0,
            ComposerMenu::Effort => 204.0,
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
                    "agy-ctx-file",
                    "icons/file-code.svg",
                    "Attach file…",
                    Some("@"),
                    cx.listener(|v, _, w, cx| {
                        v.s.composer_menu = None;
                        v.pick_context_files(false, w, cx);
                    }),
                ))
                .child(menu_action_row(
                    "agy-ctx-image",
                    "icons/image.svg",
                    "Attach image…",
                    Some("PNG/JPG"),
                    cx.listener(|v, _, w, cx| {
                        v.s.composer_menu = None;
                        v.pick_context_files(true, w, cx);
                    }),
                ))
                .child(menu_action_row(
                    "agy-ctx-capabilities",
                    "icons/terminal.svg",
                    "Capabilities…",
                    Some("/tools"),
                    cx.listener(|v, _, w, cx| {
                        v.open_capabilities(crate::services::capabilities::Page::Mcp, w, cx)
                    }),
                ))
                .child(menu_action_row(
                    "agy-ctx-handoff",
                    "icons/terminal.svg",
                    "Draft in Codex…",
                    None,
                    cx.listener(|v, _, _, cx| v.handoff(cx)),
                ))
                .child(menu_action_row(
                    "agy-ctx-paste",
                    "icons/paperclip.svg",
                    "Paste clipboard image",
                    Some("Ctrl+V"),
                    cx.listener(|v, _, w, cx| {
                        v.focus(w, cx);
                        v.s.composer_menu = None;
                        if !v.try_paste_clipboard_image(cx) {
                            v.s.banner_notice =
                                Some("No image is currently on the clipboard.".into());
                        }
                        cx.notify();
                    }),
                ))
                .child(div().h(px(1.0)).my(px(2.0)).bg(theme::edge_soft()))
                .child(menu_action_row(
                    "agy-ctx-dir",
                    "icons/folder.svg",
                    "Add workspace folder…",
                    None,
                    cx.listener(|v, _, w, cx| {
                        v.s.composer_menu = None;
                        v.pick_additional_dir(w, cx);
                    }),
                ))
                .into_any_element(),
            ComposerMenu::Mode => {
                let modes: Vec<(String, String, Option<String>)> = self
                    .s
                    .config_option("mode")
                    .map(|opt| {
                        opt.options
                            .iter()
                            .map(|c| (c.value.clone(), c.name.clone(), c.description.clone()))
                            .collect()
                    })
                    .filter(|v: &Vec<_>| !v.is_empty())
                    .unwrap_or_else(|| {
                        vec![
                            (
                                "default".into(),
                                "Default".into(),
                                Some("Ask before edits and commands.".into()),
                            ),
                            (
                                "accept-edits".into(),
                                "Accept edits".into(),
                                Some("Approve workspace edits automatically.".into()),
                            ),
                            (
                                "auto".into(),
                                "Auto".into(),
                                Some("Approve edits and safe commands in sandbox.".into()),
                            ),
                            (
                                "plan".into(),
                                "Plan".into(),
                                Some("Plan carefully before executing.".into()),
                            ),
                        ]
                    });
                let current = self
                    .s
                    .config_option("mode")
                    .map(|o| o.current_value.clone())
                    .unwrap_or_else(|| self.s.current_mode.clone());
                let sandbox = self.s.settings.sandbox_enabled;
                div()
                    .w_full()
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(modes.into_iter().enumerate().map(|(i, (val, name, desc))| {
                        let active = val == current;
                        div()
                            .id(("agy-mode-opt", i))
                            .tab_index(0)
                            .focus_visible(|s| s.bg(theme::selection()))
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .when(active, |r| r.bg(theme::selection()))
                            .when(!active, |r| r.hover(|s| s.bg(theme::panel_hover())))
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.s.composer_menu = None;
                                v.set_config_option("mode", val.clone(), cx);
                            }))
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
                                    .when_some(desc, |c, d| {
                                        c.child(detail_text(d).text_color(theme::git_ignored()))
                                    }),
                            )
                            .when(active, |r| r.child(check_mark()))
                    }))
                    .child(div().h(px(1.0)).my(px(2.0)).bg(theme::edge_soft()))
                    .child(menu_action_row(
                        "agy-mode-sandbox",
                        "icons/shield.svg",
                        if sandbox {
                            "Terminal sandbox: On"
                        } else {
                            "Terminal sandbox: Off"
                        },
                        None,
                        cx.listener(|v, _, _, cx| {
                            v.s.composer_menu = None;
                            v.toggle_sandbox(cx);
                        }),
                    ))
                    .child(menu_action_row(
                        "agy-mode-settings",
                        "icons/cog.svg",
                        "Permissions & CLI settings…",
                        None,
                        cx.listener(|v, _, _, cx| {
                            v.s.composer_menu = None;
                            v.s.popover = Some(RightPopover::Settings);
                            cx.notify();
                        }),
                    ))
                    .into_any_element()
            }
            ComposerMenu::Model | ComposerMenu::Effort => {
                let (key, title, empty) = if kind == ComposerMenu::Model {
                    (
                        "model",
                        "Model",
                        "No models available. Check the AGY connection.",
                    )
                } else {
                    (
                        "thought_level",
                        "Thinking effort",
                        "No effort levels available for this model.",
                    )
                };
                let option = self.s.config_option(key);
                let choices = option.map(|opt| opt.options.as_slice()).unwrap_or_default();
                div()
                    .w_full()
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        detail_text(title)
                            .px(px(9.0))
                            .py(px(5.0))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .when(choices.is_empty(), |el| {
                        el.child(detail_text(empty).p(px(9.0)))
                    })
                    .children(choices.iter().enumerate().map(|(i, choice)| {
                        let active = option.is_some_and(|opt| choice.value == opt.current_value);
                        let value = choice.value.clone();
                        div()
                            .id(("agy-choice", i))
                            .debug_selector(|| format!("agy-choice-{i}"))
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
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.s.composer_menu = None;
                                v.set_config_option(key, value.clone(), cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .line_height(px(18.0))
                                    .text_color(theme::bone())
                                    .child(choice.name.clone()),
                            )
                            .when(active, |r| r.child(check_mark()))
                    }))
                    .into_any_element()
            }
        };

        div()
            .id(("agy-composer-menu", kind as usize))
            .debug_selector(|| "agy-menu".into())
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
                    v.s.composer_menu = None;
                    cx.notify();
                }
            }))
            .child(content)
    }

    fn composer_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        // Autocomplete popup keyboard navigation (`@` files or `/` commands).
        if let Some(ac) = &mut self.s.autocomplete {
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
                        AutocompleteState::Commands { query, .. } => {
                            let q = query.clone();
                            self.s.filtered_commands(&q).len()
                        }
                    };
                    if let Some(ac) = &mut self.s.autocomplete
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
                    self.s.autocomplete = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        if key == "escape" {
            if self.s.composer_menu.take().is_some() || self.s.popover.take().is_some() {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.s.is_working() {
                cx.stop_propagation();
                self.cancel_active_turn(cx);
                return;
            }
        }

        // Enter sends (or queues follow-up); Shift+Enter inserts a newline.
        if key == "enter" {
            cx.stop_propagation();
            self.submit_composer(w, cx);
        }
    }
}

fn composer_chip(id: &'static str, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .cursor_pointer()
        .tab_index(0)
        .font_family(chrome::CHROME_FONT)
        .text_size(px(12.0))
        .text_color(if active { theme::bone() } else { theme::ash() })
        .when(active, |el| el.bg(theme::selection()))
        .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
        .focus_visible(|s| s.border_1().border_color(theme::focus()))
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
