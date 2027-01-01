//! One compact capability browser shared by both composers and Agentic settings.
use super::controls::{ButtonVariant as Style, button, detail_text};
use crate::services::capabilities::{Action, Page, Provider, Row, Source};
use crate::theme;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, KeyDownEvent, MouseButton, Subscription, Task,
    Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

pub(super) struct Sheet {
    source: Source,
    page: Page,
    rows: Vec<Row>,
    search: Entity<InputState>,
    target: Entity<InputState>,
    _subscription: Subscription,
    task: Option<Task<()>>,
    notice: Option<String>,
    expanded: Option<usize>,
    confirm: Option<(String, Action)>,
    local: bool,
    adding: bool,
    limit: usize,
}
pub(super) enum Choice {
    Close,
    Use(Action),
}
impl EventEmitter<Choice> for Sheet {}
pub(super) type Overlay = Option<(Entity<Sheet>, Subscription)>;
impl Sheet {
    pub(super) fn new(source: Source, page: Page, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(w, cx).placeholder("Search"));
        let target =
            cx.new(|cx| InputState::new(w, cx).placeholder("https://… or [\"command\", \"arg\"]"));
        let sub = cx.subscribe(&search, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                v.limit = 40;
                cx.notify();
            }
        });
        let mut v = Self {
            source,
            page,
            rows: vec![],
            search,
            target,
            _subscription: sub,
            task: None,
            notice: None,
            expanded: None,
            confirm: None,
            local: true,
            adding: false,
            limit: 40,
        };
        v.load(None, cx);
        v
    }
    pub(super) fn focus(&self, w: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |i, cx| i.focus(w, cx));
    }
    fn load(&mut self, action: Option<Action>, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        self.confirm = None;
        self.notice = None;
        self.expanded = None;
        let source = self.source.clone();
        let page = self.page;
        let changed = action.is_some();
        let work = cx
            .background_executor()
            .spawn(async move { source.run(page, action) });
        self.task = Some(cx.spawn(async move |view, cx| {
            let result = work.await;
            let _ = view.update(cx, |v, cx| {
                v.task = None;
                match result {
                    Ok(rows) => {
                        v.rows = rows;
                        if changed {
                            v.notice = Some(
                                if v.source.provider == Provider::Agy || v.page == Page::Plugins {
                                    "Updated. Reopen the pane to load changes."
                                } else {
                                    "Updated."
                                }
                                .into(),
                            );
                        }
                    }
                    Err(message) => v.notice = Some(message.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn clear(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.adding = false;
        self.confirm = None;
        self.expanded = None;
        self.limit = 40;
        self.search.update(cx, |i, cx| i.set_value("", w, cx));
        self.target.update(cx, |i, cx| i.set_value("", w, cx));
        self.focus(w, cx);
    }
    fn switch(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        self.clear(w, cx);
        self.page = page;
        self.rows.clear();
        self.load(None, cx);
    }
    fn choose(&mut self, title: String, action: Action, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        match action {
            Action::Insert(..) => cx.emit(Choice::Use(action)),
            Action::Reveal(path) => cx.reveal_path(&path),
            Action::Connect(url) => cx.open_url(&url),
            Action::Reload => self.load(Some(action), cx),
            _ => self.confirm = Some((title, action)),
        }
        cx.notify();
    }
    fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.take().is_some() {
            self.focus(w, cx);
        } else if self.adding {
            self.clear(w, cx);
        } else {
            cx.emit(Choice::Close);
        }
        cx.notify();
    }
    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.task.is_none();
        let query = self.search.read(cx).value().trim().to_owned();
        if let Some((label, action)) = &self.confirm {
            let action = action.clone();
            let destructive = matches!(action, Action::Remove(_));
            let note = match &action {
                Action::PaneServer(..) | Action::Forget(_) => {
                    "This affects new and resumed chats in this pane until it closes. Only add trusted servers. They can run code and access data."
                }
                Action::Agent(_) => {
                    "This restarts Antigravity and returns to history. Your saved conversations remain available."
                }
                Action::Install(_) | Action::Add(..) | Action::Toggle(_, true) => {
                    "Only enable sources you trust. They can run code and access data with provider permissions. This changes your provider configuration."
                }
                Action::Login(_) => "Complete sign-in in your browser, then refresh MCP.",
                _ => "This changes the provider configuration and can affect other sessions.",
            };
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(12.))
                .child(label.clone())
                .child(detail_text(note))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            button("cap-cancel", "Cancel", Style::Secondary, 28., 10., true)
                                .on_click(cx.listener(|v, _, w, cx| v.back(w, cx))),
                        )
                        .child(
                            button(
                                "cap-confirm",
                                "Confirm",
                                if destructive {
                                    Style::Danger
                                } else {
                                    Style::Primary
                                },
                                28.,
                                10.,
                                true,
                            )
                            .on_click(cx.listener(
                                move |v, _, w, cx| {
                                    if matches!(
                                        action,
                                        Action::Agent(_)
                                            | Action::PaneServer(..)
                                            | Action::Forget(_)
                                    ) {
                                        cx.emit(Choice::Use(action.clone()));
                                        return;
                                    }
                                    v.clear(w, cx);
                                    v.load(Some(action.clone()), cx);
                                },
                            )),
                        ),
                )
                .into_any_element();
        }
        if self.adding {
            let mcp = self.page == Page::Mcp;
            return div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .when(mcp && self.source.in_pane, |el| {
                    el.child(
                        div().flex().gap(px(4.)).children(
                            [(true, "This pane"), (false, "Provider")]
                                .into_iter()
                                .enumerate()
                                .map(|(i, (local, label))| {
                                    button(
                                        ("cap-scope", i),
                                        label,
                                        if local == self.local {
                                            Style::Secondary
                                        } else {
                                            Style::Quiet
                                        },
                                        26.,
                                        8.,
                                        true,
                                    )
                                    .on_click(cx.listener(
                                        move |v, _, _, cx| {
                                            v.local = local;
                                            cx.notify();
                                        },
                                    ))
                                }),
                        ),
                    )
                })
                .when_some(self.notice.clone(), |el, n| el.child(detail_text(n)))
                .child(detail_text(if mcp {
                    "Server name"
                } else {
                    "Plugin name or plugin@marketplace"
                }))
                .child(Input::new(&self.search))
                .when(mcp, |el| {
                    el.child(detail_text(
                        "Server URL or command array · keep credentials in the provider CLI",
                    ))
                    .child(Input::new(&self.target))
                })
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            button("cap-back", "Cancel", Style::Secondary, 28., 10., true)
                                .on_click(cx.listener(|v, _, w, cx| v.back(w, cx))),
                        )
                        .child(
                            button(
                                "cap-review",
                                "Review",
                                Style::Primary,
                                28.,
                                10.,
                                !query.is_empty(),
                            )
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if query.is_empty() {
                                    return;
                                }
                                let target = v.target.read(cx).value().trim().to_string();
                                let (title, a) = if mcp {
                                    if let Err(e) = crate::services::capabilities::Server::parse(
                                        &query, &target,
                                    ) {
                                        v.notice = Some(e.into());
                                        cx.notify();
                                        return;
                                    }
                                    let a = if v.source.in_pane && v.local {
                                        Action::PaneServer(query.clone(), target)
                                    } else {
                                        Action::Add(query.clone(), target)
                                    };
                                    (format!("Add or replace {query}?"), a)
                                } else {
                                    (format!("Install {query}?"), Action::Install(query.clone()))
                                };
                                v.choose(title, a, cx);
                            })),
                        ),
                )
                .into_any_element();
        }
        let q = query.to_lowercase();
        let matches: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                q.is_empty()
                    || r.name.to_lowercase().contains(&q)
                    || r.detail.to_lowercase().contains(&q)
                    || r.items.iter().any(|n| n.to_lowercase().contains(&q))
            })
            .collect();
        let add = matches!(self.page, Page::Mcp | Page::Plugins);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .child(Input::new(&self.search)),
                    )
                    .when(ready && add, |el| {
                        el.child(
                            button(
                                "cap-add",
                                if self.page == Page::Mcp {
                                    "Add server"
                                } else {
                                    "Install"
                                },
                                Style::Secondary,
                                27.,
                                8.,
                                true,
                            )
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.clear(w, cx);
                                v.notice = None;
                                v.adding = true;
                                cx.notify();
                            })),
                        )
                    })
                    .when(
                        ready && add && self.source.provider == Provider::Codex,
                        |el| {
                            el.child(
                                button(
                                    "cap-sync",
                                    if self.page == Page::Mcp {
                                        "Reload"
                                    } else {
                                        "Update catalog"
                                    },
                                    Style::Quiet,
                                    27.,
                                    6.,
                                    true,
                                )
                                .on_click(cx.listener(
                                    |v, _, _, cx| {
                                        if v.page == Page::Mcp {
                                            v.load(Some(Action::Reload), cx)
                                        } else {
                                            v.choose(
                                                "Update plugin marketplaces?".into(),
                                                Action::Upgrade,
                                                cx,
                                            )
                                        }
                                    },
                                )),
                            )
                        },
                    )
                    .when(ready, |el| {
                        el.child(
                            button("cap-refresh", "Refresh", Style::Quiet, 27., 6., true)
                                .on_click(cx.listener(|v, _, _, cx| v.load(None, cx))),
                        )
                    }),
            )
            .when(!ready, |el| {
                el.child(detail_text("Checking with the provider…"))
            })
            .when_some(self.notice.clone(), |el, n| el.child(detail_text(n)))
            .when(
                self.source.provider == Provider::Agy && self.page == Page::Mcp,
                |el| {
                    el.child(detail_text(
                        "Configured servers · use Antigravity for authentication and live tools.",
                    ))
                },
            )
            .child(
                div()
                    .id("cap-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(ready && matches.is_empty() && self.notice.is_none(), |el| {
                        el.child(div().py(px(16.)).child(detail_text(if q.is_empty() {
                            "Nothing available for this project."
                        } else {
                            "No matches."
                        })))
                    })
                    .children(matches.iter().take(self.limit).map(|&(i, r)| {
                        let expanded = self.expanded == Some(i);
                        div()
                            .py(px(9.))
                            .border_b_1()
                            .border_color(theme::edge_soft())
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(100.))
                                            .truncate()
                                            .child(r.name.clone()),
                                    )
                                    .when(!r.items.is_empty(), |el| {
                                        el.child(
                                            button(
                                                ("cap-detail", i),
                                                if expanded { "Hide" } else { "Details" },
                                                Style::Quiet,
                                                24.,
                                                6.,
                                                true,
                                            )
                                            .on_click(
                                                cx.listener(move |v, _, _, cx| {
                                                    v.expanded = (!expanded).then_some(i);
                                                    cx.notify()
                                                }),
                                            ),
                                        )
                                    })
                                    .children(r.actions.iter().enumerate().map(
                                        |(j, (label, a))| {
                                            let a = a.clone();
                                            let title = format!("{label} {}?", r.name);
                                            button(
                                                ("cap-action", i * 8 + j),
                                                *label,
                                                Style::Quiet,
                                                24.,
                                                6.,
                                                ready,
                                            )
                                            .on_click(
                                                cx.listener(move |v, _, _, cx| {
                                                    v.choose(title.clone(), a.clone(), cx)
                                                }),
                                            )
                                        },
                                    )),
                            )
                            .child(div().truncate().child(detail_text(r.detail.clone())))
                            .when(expanded, |el| {
                                el.children(
                                    r.items
                                        .iter()
                                        .map(|s| div().pl(px(12.)).child(detail_text(s.clone()))),
                                )
                            })
                    }))
                    .when(matches.len() > self.limit, |el| {
                        el.child(
                            button("cap-more", "Show more", Style::Secondary, 26., 8., true)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.limit += 40;
                                    cx.notify()
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}
impl Render for Sheet {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let codex = self.source.provider == Provider::Codex;
        let ready = self.task.is_none();
        div()
            .id("capability-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme::scrim())
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    cx.stop_propagation();
                    v.back(w, cx)
                }),
            )
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    v.back(w, cx)
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("capabilities")
                    .debug_selector(|| "capabilities".into())
                    .tab_group()
                    .occlude()
                    .w(px(560.))
                    .max_w_full()
                    .h(px(430.))
                    .max_h_full()
                    .border_1()
                    .border_color(theme::edge())
                    .rounded(px(10.))
                    .shadow_md()
                    .bg(theme::panel_lift())
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .overflow_hidden()
                    .text_size(px(13.))
                    .text_color(theme::bone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(if codex {
                                "Codex · Capabilities"
                            } else {
                                "Antigravity · Capabilities"
                            })
                            .child(
                                button("cap-close", "Close", Style::Quiet, 24., 6., true)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Choice::Close))),
                            ),
                    )
                    .when(!self.adding && self.confirm.is_none(), |el| {
                        el.child(
                            div().flex().flex_wrap().gap(px(3.)).children(
                                [
                                    Page::Mcp,
                                    Page::Plugins,
                                    Page::Skills,
                                    Page::Hooks,
                                    Page::Agents,
                                    Page::Apps,
                                ]
                                .into_iter()
                                .filter(|p| codex || *p != Page::Apps)
                                .enumerate()
                                .map(|(i, page)| {
                                    button(
                                        ("cap-page", i),
                                        page.title(),
                                        if self.page == page {
                                            Style::Secondary
                                        } else {
                                            Style::Quiet
                                        },
                                        26.,
                                        8.,
                                        ready,
                                    )
                                    .on_click(cx.listener(move |v, _, w, cx| v.switch(page, w, cx)))
                                }),
                            ),
                        )
                    })
                    .child(self.body(cx)),
            )
    }
}
