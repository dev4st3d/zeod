//! Right-rail floating cards: Running subagents (`09`), Task progress (`10`), and
//! Antigravity Permissions & CLI Settings overlay.

use gpui::{
    AnyElement, Context, Div, FontWeight, IntoElement, Stateful, Window, div, prelude::*, px,
};
use gpui_component::input::Input;

use super::AgyPane;
use super::state::{ConnectionState, RightPopover, RuleBucket, format_duration, format_tokens};
use crate::services::agy::protocol::{PlanStatus, ToolCallStatus};
use crate::theme;
use crate::views::controls::{
    ButtonVariant, FocusVisible, button, detail_text, icon_button, segmented_option, text_tooltip,
};

impl AgyPane {
    pub(super) fn render_right_popover(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let kind = self.s.popover?;
        let card: AnyElement = match kind {
            RightPopover::Subagents => self.render_subagents_card(cx).into_any_element(),
            RightPopover::Tasks => self.render_tasks_card(cx).into_any_element(),
            RightPopover::Settings => {
                return Some(
                    div()
                        .absolute()
                        .inset_0()
                        .pt(px(48.0))
                        .pb(px(12.0))
                        .px(px(12.0))
                        .flex()
                        .flex_col()
                        .items_end()
                        .child(self.render_settings_card(window, cx))
                        .into_any_element(),
                );
            }
        };
        Some(
            div()
                .absolute()
                .top(px(50.0))
                .right(px(16.0))
                .child(card)
                .into_any_element(),
        )
    }

    fn render_subagents_card(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        popover_shell("agy-subagents-card", "Running subagents", 300.0, cx).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .when(self.s.subagents.is_empty(), |c| {
                    c.child(detail_text(
                        "No subagents have been launched in this session.",
                    ))
                })
                .children(self.s.subagents.iter().map(|sub| {
                    let (glyph, color) = match sub.status {
                        ToolCallStatus::Completed => ("✓", theme::success()),
                        ToolCallStatus::Failed => ("✕", theme::error()),
                        ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                            ("◌", theme::focus())
                        }
                    };
                    div()
                        .flex()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(14.0))
                                .text_size(px(13.0))
                                .text_color(color)
                                .flex_shrink_0()
                                .child(glyph),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_size(px(13.0))
                                                .text_color(theme::bone())
                                                .child(sub.role.clone()),
                                        )
                                        .child(
                                            detail_text(format_duration(sub.elapsed_secs()))
                                                .font_family(theme::mono())
                                                .text_color(theme::git_ignored()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .line_height(px(17.0))
                                        .text_color(theme::ash())
                                        .child(sub.detail.clone()),
                                ),
                        )
                })),
        )
    }

    fn render_tasks_card(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (done, total, in_progress) = self.s.plan_counts();
        let summary_left = if total == 0 {
            "No steps reported yet".to_owned()
        } else {
            format!("{done} of {total} complete")
        };
        let summary_right = (in_progress > 0).then(|| format!("{in_progress} in progress"));

        popover_shell("agy-tasks-card", "Task progress", 300.0, cx)
            .when(total > 0, |card| {
                card.child(div().w_full().flex().items_center().gap(px(4.0)).children(
                    self.s.plan.iter().map(|step| {
                        let color = match step.status {
                            PlanStatus::Completed => theme::success(),
                            PlanStatus::InProgress => theme::focus(),
                            PlanStatus::Failed => theme::error(),
                            PlanStatus::Pending | PlanStatus::Skipped => theme::edge(),
                        };
                        div().flex_1().h(px(4.0)).rounded(px(2.0)).bg(color)
                    }),
                ))
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(detail_text(summary_left))
                    .when_some(summary_right, |row, text| {
                        row.child(detail_text(text).text_color(theme::focus()))
                    }),
            )
            .when(!self.s.plan.is_empty(), |card| {
                card.child(div().flex().flex_col().gap(px(8.0)).pt(px(4.0)).children(
                    self.s.plan.iter().map(|step| {
                        let (glyph, glyph_color, text_color, weight) = match step.status {
                            PlanStatus::Completed => {
                                ("✓", theme::success(), theme::ash(), FontWeight::NORMAL)
                            }
                            PlanStatus::InProgress => {
                                ("◌", theme::focus(), theme::bone(), FontWeight::MEDIUM)
                            }
                            PlanStatus::Failed => {
                                ("✕", theme::error(), theme::error(), FontWeight::MEDIUM)
                            }
                            PlanStatus::Skipped => (
                                "–",
                                theme::git_ignored(),
                                theme::git_ignored(),
                                FontWeight::NORMAL,
                            ),
                            PlanStatus::Pending => {
                                ("○", theme::git_ignored(), theme::ash(), FontWeight::NORMAL)
                            }
                        };
                        div()
                            .flex()
                            .items_start()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .w(px(14.0))
                                    .text_size(px(12.5))
                                    .text_color(glyph_color)
                                    .flex_shrink_0()
                                    .child(glyph),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .line_height(px(18.0))
                                    .font_weight(weight)
                                    .text_color(text_color)
                                    .child(step.content.clone()),
                            )
                    }),
                ))
            })
    }

    fn render_settings_card(&self, _window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let s = &self.s.settings;
        let permissions = self.s.settings_permissions;
        let count = s.allow_rules.len() + s.ask_rules.len() + s.deny_rules.len();
        popover_shell("agy-settings-card", "Antigravity settings", 412.0, cx)
            .debug_selector(|| "agy-settings".into())
            .max_w_full()
            .min_h_0()
            .max_h(px(560.0))
            .overflow_hidden()
            .shadow_md()
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .p(px(3.0))
                    .rounded(px(6.0))
                    .bg(theme::floor())
                    .child(
                        segmented_option("agy-general", "General", !permissions)
                            .flex_1()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.s.settings_permissions = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        segmented_option(
                            "agy-permissions",
                            format!("Permission rules ({count})"),
                            permissions,
                        )
                        .flex_1()
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.s.settings_permissions = true;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .id(("agy-settings-body", permissions as usize))
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(if permissions {
                        self.render_rule_settings(cx)
                    } else {
                        self.render_general_settings(cx)
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(theme::edge_soft())
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .when_some(self.s.settings_notice.clone(), |d, note| {
                        d.child(detail_text(note).text_color(theme::focus()))
                    })
                    .when(s.project_settings_exists, |d| {
                        d.child(detail_text("Project overrides in .gemini/settings.json"))
                    })
                    .child(
                        detail_text(format!("Global · {}", s.path.display()))
                            .truncate()
                            .text_color(theme::git_ignored()),
                    ),
            )
    }

    fn render_general_settings(&self, cx: &mut Context<Self>) -> Div {
        let s = &self.s.settings;
        let version = (!self.s.agent_info.version.is_empty())
            .then(|| format!("agy {}", self.s.agent_info.version));
        let (status_label, status_color) = match &self.s.connection {
            ConnectionState::Ready => ("Signed in", theme::success()),
            ConnectionState::Connecting => ("Connecting…", theme::ash()),
            ConnectionState::AuthRequired(_) => ("Sign in required", theme::modified()),
            ConnectionState::Disconnected(_) => ("Disconnected", theme::error()),
        };
        let heading = self
            .s
            .agent_info
            .tier_name
            .clone()
            .unwrap_or_else(|| "Antigravity CLI".to_owned());
        let usage = (self.s.usage.size > 0).then(|| {
            format!(
                "{} / {} context tokens",
                format_tokens(self.s.usage.used),
                format_tokens(self.s.usage.size)
            )
        });
        let needs_sign_in = matches!(self.s.connection, ConnectionState::AuthRequired(_));
        let is_disconnected = matches!(self.s.connection, ConnectionState::Disconnected(_));

        div().w_full().flex().flex_col().gap(px(16.0))
        .child(
            div()
                .p(px(11.0))
                .rounded(px(8.0))
                .bg(theme::floor())
                .border_1()
                .border_color(theme::edge_soft())
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(12.5))
                                        .text_color(theme::bone())
                                        .truncate()
                                        .child(heading),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .size(px(6.0))
                                                .rounded_full()
                                                .bg(status_color),
                                        )
                                        .child(
                                            detail_text(status_label)
                                                .text_color(status_color),
                                        ),
                                ),
                        )
                        .when_some(version, |row, ver| {
                            row.child(
                                detail_text(ver)
                                    .flex_shrink_0()
                                    .font_family(theme::mono())
                                    .text_color(theme::git_ignored()),
                            )
                        }),
                )
                .when_some(usage, |card, text| {
                    let ratio = self.s.usage.used as f32 / self.s.usage.size as f32;
                    card.child(detail_text(text))
                        .child(
                            div().h(px(4.0)).rounded_full().bg(theme::edge()).child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(theme::focus())
                                    .w(gpui::relative(ratio.min(1.0))),
                            ),
                        )
                })
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(needs_sign_in, |row| {
                            row.child(
                                button(
                                    "agy-set-login",
                                    "Sign in",
                                    ButtonVariant::Primary,
                                    26.0,
                                    10.0,
                                    true,
                                )
                                .debug_selector(|| "agy-set-login".into())
                                .on_click(cx.listener(|v, _, _, cx| v.trigger_login(cx))),
                            )
                        })
                        .child(
                            button(
                                "agy-set-restart",
                                if is_disconnected {
                                    "Reconnect"
                                } else {
                                    "Restart session"
                                },
                                ButtonVariant::Secondary,
                                26.0,
                                10.0,
                                true,
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.restart_worker(w, cx))),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(12.5))
                        .text_color(theme::bone())
                        .child("Execution & sandbox"),
                )
                .child(setting_toggle_row(
                    "agy-toggle-sandbox",
                    "Terminal sandbox",
                    "Run shell commands in the OS sandbox. Restart AGY after changing this.",
                    s.sandbox_enabled,
                    false,
                    cx.listener(|v, _, _, cx| v.toggle_sandbox(cx)),
                ))
                .child(setting_toggle_row(
                    "agy-toggle-skip-perms",
                    "Skip all permission prompts",
                    "Restarts AGY and bypasses approvals for this session. Use only in trusted projects.",
                    s.skip_permissions,
                    true,
                    cx.listener(|v, _, w, cx| v.toggle_skip_permissions(w, cx)),
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(12.5))
                                .text_color(theme::bone())
                                .child("Additional workspace folders"),
                        )
                        .child(
                            button(
                                "agy-add-dir-btn",
                                "+ Add",
                                ButtonVariant::Quiet,
                                24.0,
                                8.0,
                                true,
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.pick_additional_dir(w, cx))),
                        ),
                )
                .when(s.additional_dirs.is_empty(), |box_| {
                    box_.child(detail_text("Only the current workspace is available."))
                })
                .children(s.additional_dirs.iter().enumerate().map(|(i, dir)| {
                    div()
                        .id(("agy-dir-item", i))
                        .h(px(26.0))
                        .pl(px(8.0))
                        .pr(px(4.0))
                        .rounded(px(4.0))
                        .bg(theme::floor())
                        .border_1()
                        .border_color(theme::edge_soft())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(theme::mono())
                                .text_size(px(11.0))
                                .text_color(theme::ash())
                                .child(dir.to_string_lossy().into_owned()),
                        )
                        .child(
                            icon_button(("agy-dir-rm", i), "icons/close.svg", 11.0, 20.0, true)
                                .tooltip(text_tooltip("Remove folder"))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.remove_additional_dir(i, cx);
                                })),
                        )
                })),
        )
    }

    fn render_rule_settings(&self, cx: &mut Context<Self>) -> Div {
        let s = &self.s.settings;
        let bucket = self.s.settings_rule_bucket;
        let rules = match bucket {
            RuleBucket::Allow => &s.allow_rules,
            RuleBucket::Ask => &s.ask_rules,
            RuleBucket::Deny => &s.deny_rules,
        };
        div().w_full().child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(12.5))
                                .text_color(theme::bone())
                                .child("Permission rules"),
                        )
                        .child(
                            detail_text("Deny > Ask > Allow")
                                .font_family(theme::mono())
                                .text_color(theme::git_ignored()),
                        ),
                )
                .child(
                    div()
                        .p(px(2.0))
                        .rounded(px(5.0))
                        .bg(theme::floor())
                        .border_1()
                        .border_color(theme::edge_soft())
                        .flex()
                        .gap(px(2.0))
                        .child(
                            segmented_option(
                                "agy-rule-allow",
                                format!("Allow ({})", s.allow_rules.len()),
                                bucket == RuleBucket::Allow,
                            )
                            .flex_1()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.s.settings_rule_bucket = RuleBucket::Allow;
                                cx.notify();
                            })),
                        )
                        .child(
                            segmented_option(
                                "agy-rule-ask",
                                format!("Ask ({})", s.ask_rules.len()),
                                bucket == RuleBucket::Ask,
                            )
                            .flex_1()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.s.settings_rule_bucket = RuleBucket::Ask;
                                cx.notify();
                            })),
                        )
                        .child(
                            segmented_option(
                                "agy-rule-deny",
                                format!("Deny ({})", s.deny_rules.len()),
                                bucket == RuleBucket::Deny,
                            )
                            .flex_1()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.s.settings_rule_bucket = RuleBucket::Deny;
                                cx.notify();
                            })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.rule_input)
                                    .h(px(28.0))
                                    .font_family(theme::mono())
                                    .text_size(px(11.5)),
                            ),
                        )
                        .child(
                            button(
                                "agy-rule-add",
                                "Add",
                                ButtonVariant::Secondary,
                                28.0,
                                10.0,
                                true,
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.add_permission_rule(w, cx))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .when(rules.is_empty(), |list| {
                            list.child(detail_text("No rules in this group. Add a rule above."))
                        })
                        .children(rules.iter().enumerate().map(|(idx, rule)| {
                            div()
                                .id(("agy-rule-item", idx))
                                .min_h(px(32.0))
                                .py(px(5.0))
                                .flex_shrink_0()
                                .pl(px(8.0))
                                .pr(px(4.0))
                                .rounded(px(4.0))
                                .bg(theme::floor())
                                .hover(|s| s.bg(theme::panel_hover()))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .line_height(px(17.0))
                                        .font_family(theme::mono())
                                        .text_size(px(11.5))
                                        .text_color(theme::bone())
                                        .child(rule.clone()),
                                )
                                .child(
                                    icon_button(
                                        ("agy-rule-rm", idx),
                                        "icons/close.svg",
                                        11.0,
                                        20.0,
                                        true,
                                    )
                                    .tooltip(text_tooltip("Remove rule"))
                                    .on_click(cx.listener(
                                        move |v, _, _, cx| {
                                            v.remove_permission_rule(bucket, idx, cx);
                                        },
                                    )),
                                )
                        })),
                ),
        )
    }
}

fn popover_shell(
    id: &'static str,
    title: &'static str,
    width: f32,
    cx: &mut Context<AgyPane>,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .p(px(14.0))
        .rounded(px(10.0))
        .bg(theme::panel_lift())
        .border_1()
        .border_color(theme::edge())
        .flex()
        .flex_col()
        .gap(px(12.0))
        .occlude()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.5))
                        .text_color(theme::bone())
                        .child(title),
                )
                .child(
                    icon_button("agy-popover-close", "icons/close.svg", 13.0, 22.0, true).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.s.popover = None;
                            cx.notify();
                        }),
                    ),
                ),
        )
}

fn setting_toggle_row(
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    enabled: bool,
    danger: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let pill_bg = if enabled {
        if danger {
            theme::error()
        } else {
            theme::focus()
        }
    } else {
        theme::edge()
    };
    div()
        .id(id)
        .tab_index(0)
        .focus_visible(|s| s.border_color(theme::focus()))
        .py(px(6.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if enabled && danger {
            theme::error()
        } else {
            gpui::transparent_black().into()
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme::panel_hover()))
        .on_click(on_click)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if danger && enabled {
                            theme::error()
                        } else {
                            theme::bone()
                        })
                        .child(title),
                )
                .child(detail_text(subtitle)),
        )
        .child(
            div()
                .flex_shrink_0()
                .w(px(34.0))
                .h(px(18.0))
                .p(px(2.0))
                .rounded(px(9.0))
                .bg(pill_bg)
                .flex()
                .items_center()
                .when(enabled, |el| el.justify_end())
                .child(div().size(px(14.0)).rounded_full().bg(if enabled {
                    theme::on_accent()
                } else {
                    theme::ash()
                })),
        )
}
