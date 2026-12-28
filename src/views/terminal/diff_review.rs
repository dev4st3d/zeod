use super::*;
use crate::services::project_git::{GitLineStats, workflow::CommitDetails};
use crate::views::commit_text;
use crate::views::controls::{
    ButtonVariant, OnClickIf, button, detail_text, icon_button, lazy_tooltip, pane_placeholder,
    segmented_option, text_tooltip,
};

fn stats(value: Option<GitLineStats>) -> gpui::AnyElement {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(5.0))
        .font_family(theme::mono())
        .text_size(px(10.0))
        .when_some(value, |r, v| {
            r.child(
                div()
                    .text_color(theme::success())
                    .child(format!("+{}", v.additions)),
            )
            .child(
                div()
                    .text_color(theme::error())
                    .child(format!("−{}", v.deletions)),
            )
        })
        .when(value.is_none(), |r| {
            r.child(div().text_color(theme::ash()).child("—"))
        })
        .into_any_element()
}

fn bar_btn(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    tip: &'static str,
    variant: ButtonVariant,
    height: f32,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    button(id, label, variant, height, 6.0, enabled)
        .text_size(px(11.0))
        .tooltip(text_tooltip(tip))
}

fn bar_icon(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    icon_button(id, icon, 14.0, 26.0, enabled).tooltip(text_tooltip(tip))
}

fn interactive_strip(
    id: impl Into<gpui::ElementId>,
    height: f32,
    gap: f32,
    bg: gpui::Rgba,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(height))
        .w_full()
        .min_w_0()
        .px(px(16.0))
        .flex()
        .items_center()
        .gap(px(gap))
        .bg(bg)
        .border_1()
        .border_color(gpui::transparent_black())
        .tab_index(0)
        .cursor_pointer()
        .hover(|s| s.bg(theme::panel_hover()))
        .focus_visible(|s| s.border_color(theme::focus()))
}

impl DiffView {
    fn copy_hash(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = &self.file.commit else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(commit.summary.id.clone()));
        self.ui.copied_hash = true;
        self.ui.copy_generation += 1;
        let gen_id = self.ui.copy_generation;
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(2));
        cx.spawn(async move |view, cx| {
            timer.await;
            let _ = view.update(cx, |v, cx| {
                if v.ui.copy_generation == gen_id {
                    v.ui.copied_hash = false;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn commit_header(&self, commit: &CommitDetails, cx: &mut Context<Self>) -> gpui::AnyElement {
        let summary = &commit.summary;
        let prefix = summary.prefix();
        let multi_parent = summary.parents.len() > 1;
        let parent_label: SharedString = if commit.parent.is_none() {
            "Empty tree".into()
        } else if multi_parent {
            format!(
                "Parent {} / {}",
                commit.parent_index + 1,
                summary.parents.len()
            )
            .into()
        } else {
            "Parent".into()
        };
        let subject_tip = summary.subject.clone();

        div()
            .px(px(12.0))
            .py(px(6.0))
            .flex_shrink_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("commit-subject")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .tooltip(lazy_tooltip(move || {
                                SharedString::from(subject_tip.clone())
                            }))
                            .when_some(prefix, |line, p| line.child(commit_text::prefix_badge(p)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.0))
                                    .line_height(px(20.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(commit_text::subject(
                                        prefix.map_or(summary.subject.as_str(), |p| p.summary),
                                    )),
                            ),
                    )
                    .when(summary.local == Some(true), |row| {
                        row.child(icon_svg("icons/arrow-up.svg", 12.0, theme::success()))
                            .child(detail_text("Unpushed").text_color(theme::success()))
                    })
                    .child(self.layout_toggle(cx))
                    .child(
                        bar_btn(
                            "commit-details",
                            if self.ui.body_expanded {
                                "Less"
                            } else {
                                "Details"
                            },
                            "Show commit details",
                            ButtonVariant::Quiet,
                            24.0,
                            true,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.ui.body_expanded = !v.ui.body_expanded;
                            if !v.ui.body_expanded {
                                v.ui.parent_picker = false;
                            }
                            cx.notify();
                        })),
                    ),
            )
            .when(self.ui.body_expanded, |panel| {
                panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .text_color(theme::ash())
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} · {}", summary.author, summary.date)),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_shrink_0()
                                .on_children_prepainted(cx.processor(
                                    |v, b: Vec<Bounds<Pixels>>, _, _| {
                                        v.ui.parent_trigger_bounds = b.first().copied();
                                    },
                                ))
                                .child(
                                    bar_btn(
                                        "commit-parent",
                                        parent_label,
                                        "Choose comparison parent",
                                        ButtonVariant::Quiet,
                                        22.0,
                                        multi_parent,
                                    )
                                    .when(multi_parent, |b| {
                                        b.child(icon_svg(
                                            "icons/chevron-down.svg",
                                            11.0,
                                            theme::ash(),
                                        ))
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click_if(
                                        multi_parent,
                                        cx.listener(|v, _, _, cx| {
                                            v.ui.parent_picker = !v.ui.parent_picker;
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        )
                        .child(
                            bar_btn(
                                "copy-commit-hash",
                                if self.ui.copied_hash {
                                    "Copied".to_owned()
                                } else {
                                    summary.short_id().to_owned()
                                },
                                "Copy full commit hash",
                                ButtonVariant::Quiet,
                                22.0,
                                true,
                            )
                            .font_family(theme::mono())
                            .on_click(cx.listener(|v, _, _, cx| v.copy_hash(cx))),
                        ),
                )
            })
            .when(self.ui.body_expanded && self.ui.parent_picker, |panel| {
                panel.child(
                    div()
                        .id("commit-parent-options")
                        .max_h(px(140.0))
                        .overflow_y_scroll()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down_out(cx.listener(|v, e: &gpui::MouseDownEvent, _, cx| {
                            if !v
                                .ui
                                .parent_trigger_bounds
                                .is_some_and(|b| b.contains(&e.position))
                            {
                                v.ui.parent_picker = false;
                                cx.notify();
                            }
                        }))
                        .children(summary.parents.iter().enumerate().map(|(idx, parent)| {
                            let short: String = parent.chars().take(7).collect();
                            button(
                                ("choose-commit-parent", idx),
                                format!("Parent {} · {short}", idx + 1),
                                ButtonVariant::Quiet,
                                28.0,
                                10.0,
                                true,
                            )
                            .w_full()
                            .justify_start()
                            .text_size(px(11.0))
                            .tooltip(lazy_tooltip(move || {
                                SharedString::from(format!("Compare with parent {}", idx + 1))
                            }))
                            .on_click(cx.listener(
                                move |v, _, w, cx| {
                                    v.ui.parent_picker = false;
                                    w.focus(&v.focus);
                                    cx.emit(DiffEvent::Review(ReviewAction::SelectParent(idx)));
                                },
                            ))
                        })),
                )
            })
            .when(
                self.ui.body_expanded && !summary.body.trim().is_empty(),
                |panel| {
                    panel.child(
                        div()
                            .id("commit-message-body")
                            .min_w_0()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(theme::bone())
                            .max_h(px(120.0))
                            .overflow_y_scroll()
                            .child(summary.body.clone()),
                    )
                },
            )
            .into_any_element()
    }

    fn committed_file_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(file) = self.file.commit.as_ref().and_then(|c| c.files.get(index)) else {
            return div().into_any_element();
        };
        let path: SharedString = file.relative_path.to_string_lossy().into_owned().into();
        let tip = path.clone();
        interactive_strip(
            ("committed-file", index),
            28.0,
            9.0,
            if index == self.file.position {
                theme::selection()
            } else {
                theme::floor()
            },
        )
        .debug_selector(move || format!("committed-file-{index}"))
        .tooltip(lazy_tooltip(move || tip.clone()))
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(DiffEvent::Review(ReviewAction::SelectFile(index)))
        }))
        .child(
            gpui::img(crate::assets::project_icon(&file.path, false, false))
                .size(px(16.0))
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(chrome::CHROME_FONT)
                .text_size(px(12.0))
                .child(path),
        )
        .child(stats(file.stats))
        .child(
            div()
                .w(px(32.0))
                .flex_shrink_0()
                .flex()
                .gap(px(2.0))
                .when_some(file.stats, |bar, s| {
                    let frac =
                        s.additions as f32 / (s.additions as f32 + s.deletions as f32).max(1.0);
                    bar.child(div().w(px(30.0 * frac)).h(px(4.0)).bg(theme::success()))
                        .child(
                            div()
                                .w(px(30.0 * (1.0 - frac)))
                                .h(px(4.0))
                                .bg(theme::error()),
                        )
                }),
        )
        .into_any_element()
    }

    fn commit_files(
        &self,
        commit: &CommitDetails,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let count = commit.files.len();
        let selected: SharedString = commit
            .files
            .get(self.file.position)
            .map(|f| f.relative_path.to_string_lossy().into_owned().into())
            .unwrap_or_default();
        let tip = selected.clone();

        div()
            .flex_shrink_0()
            .min_w_0()
            .flex()
            .flex_col()
            .border_y_1()
            .border_color(theme::edge())
            .bg(theme::floor())
            .child(
                interactive_strip("toggle-commit-files", 24.0, 8.0, theme::floor())
                    .text_size(px(11.0))
                    .tooltip(text_tooltip("Expand or collapse changed files"))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.ui.files_expanded = !v.ui.files_expanded;
                        cx.notify();
                    }))
                    .child(icon_svg(
                        if self.ui.files_expanded {
                            "icons/chevron-down.svg"
                        } else {
                            "icons/chevron-right.svg"
                        },
                        12.0,
                        theme::ash(),
                    ))
                    .child(if ready {
                        format!("Changed files · {count}")
                    } else {
                        "Changed files".into()
                    })
                    .child(
                        div()
                            .id("commit-selected-file")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::ash())
                            .tooltip(lazy_tooltip(move || tip.clone()))
                            .child(selected),
                    )
                    .when(ready, |r| r.child(stats(commit.stats()))),
            )
            .when(self.ui.files_expanded && count > 0, |panel| {
                panel.child(
                    uniform_list(
                        "committed-files",
                        count,
                        cx.processor(|v, range: Range<usize>, _, cx| {
                            range
                                .map(|i| v.committed_file_row(i, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(self.files_scroll.clone())
                    .h(px(count.min(4) as f32 * 28.0)),
                )
            })
            .into_any_element()
    }

    fn layout_toggle(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let opt = |split, id, label, tip| {
            segmented_option(id, label, self.ui.split == split)
                .h(px(20.0))
                .tooltip(text_tooltip(tip))
                .on_click(cx.listener(move |v, _, _, cx| v.set_split(split, cx)))
        };
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(theme::edge())
            .child(opt(
                false,
                "diff-unified",
                "Unified",
                "Unified diff · Alt+U",
            ))
            .child(opt(true, "diff-split", "Split", "Split diff · Alt+S"))
            .into_any_element()
    }

    fn file_navigation(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (prev, next) = (
            self.file.position > 0,
            self.file.position + 1 < self.file.total,
        );
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .child(
                bar_icon(
                    "previous-change",
                    "icons/chevron-left.svg",
                    "Previous file · Alt+Up",
                    prev,
                )
                .on_click_if(
                    prev,
                    cx.listener(|_, _, _, cx| {
                        cx.emit(DiffEvent::Review(ReviewAction::Navigate(-1)))
                    }),
                ),
            )
            .child(
                div()
                    .min_w(px(28.0))
                    .text_center()
                    .font_family(theme::mono())
                    .text_size(px(10.0))
                    .text_color(theme::ash())
                    .child(format!("{}/{}", self.file.position + 1, self.file.total)),
            )
            .child(
                bar_icon(
                    "next-change",
                    "icons/chevron-right.svg",
                    "Next file · Alt+Down",
                    next,
                )
                .on_click_if(
                    next,
                    cx.listener(|_, _, _, cx| {
                        cx.emit(DiffEvent::Review(ReviewAction::Navigate(1)))
                    }),
                ),
            )
            .into_any_element()
    }

    fn working_header(
        &self,
        section: &Section,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let relative = self
            .file
            .path
            .strip_prefix(&self.workspace)
            .unwrap_or(&self.file.path)
            .to_path_buf();
        let name = relative
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = relative
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let staged = self.file.kind == DiffKind::Staged;
        let enabled = ready && !self.ui.operation_busy && self.file.total > 0;
        let kind_label = if staged { "Staged" } else { section.label };

        div()
            .h(px(36.0))
            .flex_shrink_0()
            .pl(px(12.0))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme::edge())
            .child(
                gpui::img(crate::assets::project_icon(&self.file.path, false, false))
                    .size(px(16.0))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .id("diff-file-path")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(px(8.0))
                    .overflow_hidden()
                    .tooltip(lazy_tooltip(move || {
                        SharedString::from(format!("{kind_label} — {}", relative.display()))
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    )
                    .when(staged, |t| {
                        t.child(
                            detail_text("Staged")
                                .flex_shrink_0()
                                .text_color(theme::success()),
                        )
                    })
                    .child(detail_text(dir).flex_1().min_w_0().truncate()),
            )
            .when(ready, |h| {
                h.child(stats(Some(GitLineStats {
                    additions: section.additions,
                    deletions: section.deletions,
                })))
            })
            .when(self.file.total > 1, |h| h.child(self.file_navigation(cx)))
            .child(self.layout_toggle(cx))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .when(!staged && self.can_discard(), |a| {
                        a.child(
                            bar_icon(
                                "diff-discard-file",
                                "icons/undo.svg",
                                "Discard unstaged file changes",
                                true,
                            )
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(DiffEvent::Review(ReviewAction::Discard))
                            })),
                        )
                    })
                    .child(
                        bar_icon(
                            "diff-open-file",
                            "icons/external.svg",
                            "Open file · Ctrl+O",
                            !self.ui.operation_busy,
                        )
                        .on_click_if(
                            !self.ui.operation_busy,
                            cx.listener(|_, _, _, cx| cx.emit(DiffEvent::OpenFile)),
                        ),
                    )
                    .child(
                        bar_btn(
                            "diff-stage-file",
                            if staged { "Unstage" } else { "Stage" },
                            if staged {
                                "Unstage this file"
                            } else {
                                "Stage this file"
                            },
                            ButtonVariant::Secondary,
                            24.0,
                            enabled,
                        )
                        .ml(px(4.0))
                        .px(px(10.0))
                        .on_click_if(
                            enabled,
                            cx.listener(|_, _, _, cx| {
                                cx.emit(DiffEvent::Review(ReviewAction::Stage))
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn notice(text: impl Into<SharedString>, color: gpui::Rgba) -> gpui::AnyElement {
        div()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(5.0))
            .border_b_1()
            .border_color(theme::edge_soft())
            .text_size(px(11.0))
            .text_color(color)
            .child(text.into())
            .into_any_element()
    }

    pub(super) fn render_review(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let section = &self.sections[self.ui.active];
        let ready = matches!(self.content, DiffContent::Ready(_));
        let rows = self.display.len();
        div()
            .id("git-diff-review")
            .track_focus(&self.focus)
            .tab_index(0)
            .tab_group()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme::canvas())
            .font_family(chrome::CHROME_FONT)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(12.0))
            .line_height(px(20.0))
            .text_color(theme::bone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    let changed = v.selection.take().is_some()
                        | std::mem::replace(&mut v.ui.parent_picker, false);
                    w.focus(&v.focus);
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(Self::on_key))
            .child(if let Some(commit) = &self.file.commit {
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .child(self.commit_header(commit, cx))
                    .child(self.commit_files(commit, ready, cx))
                    .into_any_element()
            } else {
                self.working_header(section, ready, cx)
            })
            .when(ready && !section.metadata.is_empty(), |p| {
                p.child(Self::notice(section.metadata.join(" · "), theme::ash()))
            })
            .when(ready && section.conflicted, |p| {
                p.child(Self::notice(
                    "Resolve this file's conflict before committing.",
                    theme::error(),
                ))
            })
            .when(ready && section.truncated, |p| {
                p.child(Self::notice(
                    "Large diff: some changes are not shown.",
                    theme::ash(),
                ))
            })
            .child(match &self.content {
                DiffContent::Loading => pane_placeholder("Loading diff…").into_any_element(),
                DiffContent::Error(err) => div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .p(px(16.0))
                    .child(div().text_color(theme::error()).child(err.clone()))
                    .child(
                        bar_btn(
                            "retry-diff",
                            "Retry",
                            "Retry diff · F5",
                            ButtonVariant::Secondary,
                            24.0,
                            true,
                        )
                        .px(px(10.0))
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(DiffEvent::Review(ReviewAction::Navigate(0)))
                        })),
                    )
                    .into_any_element(),
                DiffContent::Ready(_) if rows == 0 => pane_placeholder(if section.binary {
                    "Binary changes cannot be shown as text."
                } else if self.file.commit.is_some() && self.file.total == 0 {
                    "This commit has no file changes in this project."
                } else {
                    "No text changes"
                })
                .into_any_element(),
                DiffContent::Ready(_) => div()
                    .id("diff-horizontal-scroll")
                    .debug_selector(|| "diff-horizontal-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child({
                        let mut lines = uniform_list(
                            "diff-lines",
                            rows,
                            cx.processor(|v, range: Range<usize>, _, cx| {
                                range.map(|i| v.row(i, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(self.scroll.clone())
                        .size_full()
                        .font_family(theme::mono())
                        .text_size(px(12.0))
                        .line_height(px(ROW_HEIGHT));
                        lines.style().restrict_scroll_to_axis = Some(true);
                        lines
                    })
                    .into_any_element(),
            })
            .into_any_element()
    }
}
