//! The inspector mounts the worker's existing view. Only the compact list needs summaries.
use super::{
    FocusVisible, TabContent, TerminalView, WorkspaceTab, codex, fill_layer, flex_fill,
    icon_button, icon_svg, text_tooltip, trunc,
};
use crate::services::agent_bridge::{AgentStatus, TurnState};
use crate::theme;
use gpui::{
    AnyElement, App, Context, FontWeight, KeyDownEvent, MouseButton, Rgba, SharedString, Window,
    div, prelude::*, px, relative,
};

// Provider history IDs survive leaving and reopening a conversation. Before a
// provider assigns one, the pane's generation identifies its current chat.
#[derive(PartialEq, Eq)]
pub(super) enum ChatKey {
    Thread(String),
    Local(u64),
}

impl WorkspaceTab {
    fn chat_key(&self, cx: &App) -> Option<ChatKey> {
        let (thread, generation) = match &self.content {
            TabContent::Agy(p) => {
                let pane = p.read(cx);
                (pane.conversation_id(), pane.bridge_generation())
            }
            TabContent::Codex(p) => {
                let pane = p.read(cx);
                (pane.conversation_id(), pane.bridge_generation())
            }
            _ => return None,
        };
        Some(
            thread
                .map(|id| ChatKey::Thread(id.to_owned()))
                .unwrap_or(ChatKey::Local(generation)),
        )
    }
}

struct Row {
    id: u64,
    title: SharedString,
    icon: &'static str,
    status: AgentStatus,
    label: String,
    tint: Rgba,
}

impl Row {
    fn from_session(session: &WorkspaceTab, cx: &App) -> Option<Self> {
        let (title, icon, status, summary) = match &session.content {
            TabContent::Agy(p) => {
                let pane = p.read(cx);
                (
                    pane.title(),
                    "icons/antigravity.svg",
                    pane.bridge_status(),
                    pane.worker_summary(),
                )
            }
            TabContent::Codex(p) => {
                let pane = p.read(cx);
                (
                    pane.title(),
                    codex::ICON,
                    pane.bridge_status(),
                    pane.worker_summary(),
                )
            }
            _ => return None,
        };
        let (label, tint) = match status {
            AgentStatus::NeedsInput => ("Needs your input".into(), theme::focus()),
            AgentStatus::Offline => ("Disconnected".into(), theme::error()),
            AgentStatus::Starting => ("Starting…".into(), theme::ash()),
            AgentStatus::Working => (
                summary
                    .and_then(|(_, activity)| activity)
                    .unwrap_or_else(|| "Working…".into()),
                theme::ash(),
            ),
            AgentStatus::Idle => match summary.map(|(state, _)| state) {
                Some(TurnState::Failed) => ("Failed".into(), theme::error()),
                Some(TurnState::Completed) => ("Completed".into(), theme::success()),
                Some(TurnState::Stopped) => ("Stopped".into(), theme::ash()),
                _ => ("Ready".into(), theme::ash()),
            },
        };
        Some(Self {
            id: session.id,
            title,
            icon,
            status,
            label,
            tint,
        })
    }

    fn priority(&self) -> u8 {
        match self.status {
            AgentStatus::NeedsInput => 0,
            AgentStatus::Working | AgentStatus::Starting => 1,
            AgentStatus::Offline => 2,
            AgentStatus::Idle => 3,
        }
    }
}

impl TerminalView {
    pub(super) fn bind_worker_view(&mut self, id: u64, owner: u64, cx: &App) {
        if let Some(key) = self
            .tabs
            .iter()
            .find(|tab| tab.id == owner)
            .and_then(|t| t.chat_key(cx))
        {
            self.worker_chats.insert(id, key);
        }
    }

    pub(super) fn team_sessions<'a>(
        &'a self,
        owner: u64,
        cx: &App,
    ) -> impl Iterator<Item = &'a WorkspaceTab> + use<'a> {
        let key = self
            .tabs
            .iter()
            .find(|tab| tab.id == owner)
            .and_then(|t| t.chat_key(cx));
        self.tabs.iter().filter(move |tab| {
            self.worker_owner(tab.id) == Some(owner)
                && self.worker_chats.get(&tab.id) == key.as_ref()
        })
    }

    pub(super) fn worker_attention(&self, owner: u64, cx: &App) -> bool {
        self.has_team(owner)
            && self.team_sessions(owner, cx).any(|t| match &t.content {
                TabContent::Agy(p) => p.read(cx).needs_attention(),
                TabContent::Codex(p) => p.read(cx).needs_attention(),
                _ => false,
            })
    }

    fn release_inspected(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.inspected_session(cx).is_some_and(|s| {
            s.id == id
                && Row::from_session(s, cx)
                    .is_some_and(|r| matches!(r.status, AgentStatus::Idle | AgentStatus::Offline))
        }) {
            self.remove_tab(id, w, cx);
        }
    }

    pub(super) fn agent_content(&self, tab: &WorkspaceTab, cx: &mut Context<Self>) -> AnyElement {
        let owner = tab.id;
        if !self.has_team(owner) {
            return tab.content.view().into_any_element();
        }
        let mut rows: Vec<_> = self
            .team_sessions(owner, cx)
            .filter_map(|t| Row::from_session(t, cx))
            .collect();
        if rows.is_empty() {
            return tab.content.view().into_any_element();
        }
        rows.sort_by_key(Row::priority);
        let count = rows.len();
        let waiting = rows
            .iter()
            .filter(|r| r.status == AgentStatus::NeedsInput)
            .count();
        let working = rows.iter().filter(|r| r.priority() == 1).count();
        let collapsed = self.collapsed_teams.contains(&owner);
        let summary = if waiting == 1 {
            "1 needs input".to_owned()
        } else if waiting > 1 {
            format!("{waiting} need input")
        } else if working > 0 {
            format!("{working} active")
        } else {
            count.to_string()
        };
        let header = div()
            .id(("team-toggle", owner))
            .debug_selector(|| "team-toggle".into())
            .tab_index(0)
            .cursor_pointer()
            .rounded(px(8.))
            .hover(|s| s.bg(theme::panel_hover()))
            .focus_visible(|s| s.bg(theme::selection()))
            .h(px(32.))
            .px(px(9.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(7.))
            .child(icon_svg("icons/agent-nodes.svg", 14., theme::ash()))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Agents"))
            .when(!collapsed, |el| el.child(div().flex_1()))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(if waiting > 0 {
                        theme::focus()
                    } else {
                        theme::ash()
                    })
                    .child(summary),
            )
            .child(icon_svg(
                if collapsed {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-up.svg"
                },
                12.,
                theme::ash(),
            ))
            .on_click(cx.listener(move |v, _, _, cx| {
                if !v.collapsed_teams.remove(&owner) {
                    v.collapsed_teams.insert(owner);
                }
                cx.notify();
            }));
        let panel = div()
            .absolute()
            .right(px(14.))
            .top(px(52.))
            .max_w(relative(0.93))
            .max_h(relative(0.58))
            .when(!collapsed, |p| p.w(px(246.)))
            .flex()
            .flex_col()
            .p(px(4.))
            .occlude()
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge())
            .rounded(px(12.))
            .shadow_md()
            .text_size(px(12.))
            .text_color(theme::bone())
            .child(header)
            .when(!collapsed, |p| {
                p.child(
                    div()
                        .id(("team-rows", owner))
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(rows.into_iter().map(|row| {
                            let id = row.id;
                            div()
                                .id(("team-row", id))
                                .debug_selector(move || format!("team-row-{id}"))
                                .tab_index(0)
                                .cursor_pointer()
                                .rounded(px(8.))
                                .px(px(9.))
                                .py(px(7.))
                                .flex()
                                .items_center()
                                .gap(px(9.))
                                .hover(|s| s.bg(theme::panel_hover()))
                                .focus_visible(|s| s.bg(theme::selection()))
                                .child(icon_svg(row.icon, 15., theme::ash()))
                                .child(
                                    flex_fill()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(row.title),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(row.tint)
                                                .child(row.label),
                                        ),
                                )
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.inspect_worker(owner, id, w, cx)
                                }))
                        })),
                )
            });
        div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(tab.content.view())
            .child(panel)
            .into_any_element()
    }

    pub(super) fn inspect_worker(
        &mut self,
        owner: u64,
        id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.team_sessions(owner, cx).any(|t| t.id == id) {
            return;
        }
        self.select_tab(owner, w, cx);
        self.inspected_worker = Some(id);
        self.focus_inspected_worker(w, cx);
        cx.notify();
    }

    fn inspected_session(&self, cx: &App) -> Option<&WorkspaceTab> {
        let id = self.inspected_worker?;
        let owner = self.tabs.get(self.active)?.id;
        self.team_sessions(owner, cx).find(|t| t.id == id)
    }

    pub(super) fn focus_inspected_worker(&self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.inspected_session(cx) else {
            return false;
        };
        match &session.content {
            TabContent::Agy(p) => p.update(cx, |p, cx| p.focus(w, cx)),
            TabContent::Codex(p) => p.update(cx, |p, cx| p.focus(w, cx)),
            _ => return false,
        }
        true
    }

    pub(super) fn dismiss_worker(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.inspected_worker.take().is_none() {
            return false;
        }
        self.focus(w, cx);
        cx.notify();
        true
    }

    pub(super) fn worker_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.inspected_session(cx)?;
        let row = Row::from_session(session, cx)?;
        let id = session.id;
        let can_release = matches!(row.status, AgentStatus::Idle | AgentStatus::Offline);
        let header = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .px(px(16.))
            .h(px(46.))
            .gap(px(10.))
            .text_size(px(13.))
            .text_color(theme::bone())
            .bg(theme::panel_lift())
            .border_b_1()
            .border_color(theme::edge_soft())
            .child(icon_svg(row.icon, 17., theme::ash()))
            .child(trunc(row.title).font_weight(FontWeight::SEMIBOLD))
            .child(
                div()
                    .max_w(relative(0.36))
                    .truncate()
                    .text_color(row.tint)
                    .text_size(px(12.))
                    .child(row.label),
            )
            .when(can_release, |h| {
                h.child(
                    div()
                        .id("release-worker")
                        .tab_index(0)
                        .cursor_pointer()
                        .rounded(px(5.))
                        .px(px(7.))
                        .py(px(4.))
                        .text_color(theme::ash())
                        .text_size(px(12.))
                        .child("End session")
                        .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                        .focus_visible(|s| s.bg(theme::selection()))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.confirm_if(
                                true,
                                "End this agent session?",
                                "This removes the agent from the conversation and stops its process.",
                                "End session",
                                w,
                                cx,
                                move |v, w, cx| v.release_inspected(id, w, cx),
                            );
                        })),
                )
            })
            .child(
                icon_button("dismiss-worker", "icons/close.svg", 13., 26., true)
                    .tooltip(text_tooltip("Close viewer (Esc)"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.dismiss_worker(w, cx);
                    })),
            );
        let sheet = div()
            .id(("worker-sheet", id))
            .debug_selector(|| "worker-sheet".into())
            .relative()
            .size_full()
            .max_w(px(940.))
            .max_h(px(860.))
            .flex()
            .flex_col()
            .min_h_0()
            .rounded(px(14.))
            .border_1()
            .border_color(theme::edge())
            .bg(theme::canvas())
            .shadow_lg()
            .occlude()
            .overflow_hidden()
            // The composer maps Escape to an action before raw key handlers run.
            // Capture it here so dismissing the viewer cannot cancel the turn.
            .capture_action(cx.listener(|v, _: &gpui_component::input::Escape, w, cx| {
                if !v.worker_overlay_open(cx) {
                    cx.stop_propagation();
                    v.dismiss_worker(w, cx);
                }
            }))
            .capture_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" && !v.worker_overlay_open(cx) {
                    cx.stop_propagation();
                    w.prevent_default();
                    v.dismiss_worker(w, cx);
                }
            }))
            .child(header)
            .child(flex_fill().child(session.content.view()));
        Some(
            fill_layer()
                .flex()
                .items_center()
                .justify_center()
                .p(relative(0.045))
                .child(fill_layer().occlude().bg(theme::scrim()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _, w, cx| {
                        cx.stop_propagation();
                        v.dismiss_worker(w, cx);
                    }),
                ))
                .child(sheet)
                .into_any_element(),
        )
    }

    fn worker_overlay_open(&self, cx: &App) -> bool {
        match self.inspected_session(cx).map(|s| &s.content) {
            Some(TabContent::Agy(p)) => p.read(cx).overlay_open(),
            Some(TabContent::Codex(p)) => p.read(cx).overlay_open(),
            _ => false,
        }
    }
}
