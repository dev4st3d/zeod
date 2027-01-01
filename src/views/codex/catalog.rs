//! Project-scoped Codex history landing view and CLI-discovered model catalog.

use super::*;
use crate::services::codex::{
    CodexEffort, CodexHistoryEntry, CodexModel, CodexRole, CodexSelection, CodexThread,
};
use crate::views::controls::OnClickIf;

#[derive(Default)]
pub(super) enum LoadState {
    #[default]
    Loading,
    Ready,
    Failed(SharedString),
}

#[derive(Default)]
pub(super) struct Catalog {
    pub(super) models: Vec<CodexModel>,
    pub(super) models_state: LoadState,
    pub(super) selection: CodexSelection,
    threads: Vec<CodexThread>,
    threads_state: LoadState,
    pub(super) pending: Option<(String, String)>,
    pub(super) resumed: bool,
    pub(super) thread_id: Option<String>,
    title: Option<SharedString>,
    truncated: bool,
    history_error: Option<SharedString>,
}

impl Catalog {
    pub(super) fn selected_model(&self) -> Option<&CodexModel> {
        let id = self.selection.model.as_deref()?;
        self.models.iter().find(|model| model.id == id)
    }

    pub(super) fn select_model(&mut self, id: Option<String>) {
        let model = id
            .as_deref()
            .and_then(|id| self.models.iter().find(|model| model.id == id));
        self.selection = CodexSelection {
            model: model.map(|model| model.id.clone()),
            effort: model.and_then(|model| model.default_effort.clone()),
        };
    }

    fn select_default(&mut self) {
        self.select_model(
            self.models
                .iter()
                .find(|model| model.is_default)
                .map(|model| model.id.clone()),
        );
    }

    fn restore_selection(&mut self, selection: CodexSelection) {
        // Unknown or retired model IDs remain the server's responsibility; do not
        // invent an effort or silently force a different model on a resumed thread.
        if let Some(model) = selection
            .model
            .as_deref()
            .and_then(|id| self.models.iter().find(|model| model.id == id))
        {
            self.selection = CodexSelection {
                model: Some(model.id.clone()),
                effort: selection
                    .effort
                    .filter(|id| model.efforts.iter().any(|e| e.id == *id))
                    .or_else(|| model.default_effort.clone()),
            };
        } else {
            self.selection = CodexSelection::default();
        }
    }

    pub(super) fn can_send(&self) -> bool {
        self.selection.model.is_none()
            || (matches!(self.models_state, LoadState::Ready)
                && self.selected_model().is_some()
                && self
                    .selection
                    .effort
                    .as_deref()
                    .is_none_or(|id| self.efforts().iter().any(|e| e.id == id)))
    }

    pub(super) fn model_caption(&self) -> SharedString {
        match &self.models_state {
            LoadState::Loading => "Loading models…".into(),
            LoadState::Failed(_) => "Model unavailable".into(),
            LoadState::Ready => self
                .selected_model()
                .map(|model| model.label.clone().into())
                .unwrap_or_else(|| "CLI default".into()),
        }
    }

    pub(super) fn efforts(&self) -> &[CodexEffort] {
        self.selected_model()
            .map(|model| model.efforts.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn effort_caption(&self) -> SharedString {
        self.efforts()
            .iter()
            .find(|e| Some(e.id.as_str()) == self.selection.effort.as_deref())
            .map(|e| e.label.clone().into())
            .unwrap_or_else(|| "Default effort".into())
    }
}

impl CodexPane {
    pub(super) fn apply_models(&mut self, models: Vec<CodexModel>) {
        self.catalog.models = models;
        self.catalog.models_state = LoadState::Ready;
        let selected = std::mem::take(&mut self.catalog.selection);
        if selected.model.is_some() {
            self.catalog.restore_selection(selected);
        } else if !self.catalog.resumed && self.turns.is_empty() {
            self.catalog.select_default();
        }
    }

    pub(super) fn model_failure(&mut self, error: String) {
        self.catalog.models_state = LoadState::Failed(error.into());
    }

    pub(super) fn apply_threads(&mut self, mut threads: Vec<CodexThread>) {
        threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        self.catalog.threads = threads;
        self.catalog.threads_state = LoadState::Ready;
    }

    pub(super) fn threads_failure(&mut self, error: String) {
        self.catalog.threads_state = LoadState::Failed(error.into());
    }

    pub(super) fn reset_catalog(&mut self) {
        self.catalog = Catalog::default();
    }

    pub(super) fn new_history_state(&mut self) {
        self.catalog.pending = None;
        self.catalog.resumed = false;
        self.catalog.thread_id = None;
        self.catalog.title = None;
        self.catalog.truncated = false;
        self.catalog.history_error = None;
        self.refresh_history();
    }

    pub(super) fn refresh_models(&mut self, cx: &mut Context<Self>) {
        let Some(worker) = &self.worker else { return };
        match worker.list_models() {
            Ok(()) => self.catalog.models_state = LoadState::Loading,
            Err(error) => self.model_failure(error),
        }
        cx.notify();
    }

    pub(super) fn refresh_history(&mut self) {
        let Some(worker) = &self.worker else { return };
        match worker.list_threads() {
            Ok(()) => self.catalog.threads_state = LoadState::Loading,
            Err(error) => self.threads_failure(error),
        }
    }

    fn open_history(&mut self, id: String, title: String, cx: &mut Context<Self>) {
        if self.is_working()
            || self.connection != Connection::Ready
            || self.catalog.pending.is_some()
        {
            return;
        }
        let Some(worker) = &self.worker else { return };
        // Reopening never inherits a previous thread's write access. Server
        // permissions are explicitly reset to read-only at resume and turn/start.
        match worker.open_thread(id.clone(), CodexAccess::ReadOnly) {
            Ok(()) => {
                self.catalog.pending = Some((id, title));
                self.catalog.history_error = None;
            }
            Err(error) => self.catalog.history_error = Some(error.into()),
        }
        cx.notify();
    }

    pub(super) fn history_failure(&mut self, error: String) {
        self.catalog.pending = None;
        self.catalog.history_error = Some(error.into());
    }

    pub(super) fn apply_history(
        &mut self,
        entries: Vec<CodexHistoryEntry>,
        truncated: bool,
        selection: CodexSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, title)) = self.catalog.pending.take() else {
            return;
        };
        self.injected_instructions = None;
        self.turns.clear();
        self.queued.clear();
        self.table_sorts.clear();
        self.clear_session_overlays();
        self.restarted = false;
        self.active_copy = None;
        self.error = None;
        self.banner_notice = None;
        self.access = CodexAccess::ReadOnly;
        self.usage = CodexUsage::default();
        self.catalog.thread_id = Some(id);
        self.catalog.title = Some(title.into());
        self.catalog.resumed = true;
        self.catalog.truncated = truncated;
        self.catalog.history_error = None;
        self.viewing_history = false;
        self.search_open = false;
        self.catalog.restore_selection(selection);
        self.turns = history_turns(entries, &mut self.next_turn);
        self.update_composer_placeholder(window, cx);
        self.stream_scroll.scroll_to_bottom();
    }

    pub(super) fn chat_title(&self) -> Option<SharedString> {
        self.catalog.title.clone()
    }

    pub(super) fn history_notice(&self) -> Option<&'static str> {
        self.catalog
            .truncated
            .then_some("Recent messages shown. Earlier context remains in Codex.")
    }

    pub(super) fn render_history_landing(&self, cx: &mut Context<Self>) -> Div {
        let query = self.history_search.read(cx).value().to_lowercase();
        let busy = self.catalog.pending.is_some();
        let can_refresh = self.connection == Connection::Ready && !busy;
        let status_pill = if self.demo {
            Some(("Offline demo", theme::focus()))
        } else {
            match self.connection {
                Connection::Starting => Some(("Starting…", theme::modified())),
                Connection::Disconnected => Some(("Offline", theme::ash())),
                Connection::Ready => None,
            }
        };
        let visible_threads: Vec<&CodexThread> = self
            .catalog
            .threads
            .iter()
            .filter(|thread| query.is_empty() || thread.title.to_lowercase().contains(&query))
            .collect();

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .justify_center()
            .overflow_hidden()
            .px(px(24.0))
            .py(px(24.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .max_h_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .flex_1()
                            .max_w(px(720.0))
                            .min_w_0()
                            .min_h_0()
                            .max_h_full()
                            .flex()
                            .flex_col()
                            .gap(px(18.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(10.0))
                                            .child(icon_svg(ICON, 22.0, theme::focus()))
                                            .child(
                                                div()
                                                    .font_family(chrome::HEADING_FONT)
                                                    .text_size(px(28.0))
                                                    .line_height(px(32.0))
                                                    .text_color(theme::bone())
                                                    .child("Codex"),
                                            )
                                            .when_some(status_pill, |row, (label, color)| {
                                                row.child(status_badge(label, color))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .when(!self.turns.is_empty(), |row| {
                                                row.child(
                                                    button(
                                                        "codex-back-to-chat",
                                                        "Back to chat",
                                                        ButtonVariant::Quiet,
                                                        26.0,
                                                        10.0,
                                                        true,
                                                    )
                                                    .on_click(cx.listener(|v, _, _, cx| {
                                                        v.viewing_history = false;
                                                        cx.notify();
                                                    })),
                                                )
                                            })
                                            .child(
                                                icon_button(
                                                    "codex-history-refresh",
                                                    "icons/refresh.svg",
                                                    14.0,
                                                    26.0,
                                                    can_refresh,
                                                )
                                                .tooltip(text_tooltip("Refresh conversations"))
                                                .on_click_if(
                                                    can_refresh,
                                                    cx.listener(|v, _, _, cx| {
                                                        v.refresh_history();
                                                        cx.notify();
                                                    }),
                                                ),
                                            ),
                                    ),
                            )
                            .when_some(self.render_connection_card(cx), |col, card| col.child(card))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_size(px(14.5))
                                                    .text_color(theme::bone())
                                                    .child("Recent conversations"),
                                            )
                                            .child(
                                                detail_text(if self.demo {
                                                    "Example history"
                                                } else {
                                                    "This project"
                                                })
                                                .text_color(theme::git_ignored()),
                                            ),
                                    )
                                    .child(if self.search_open {
                                        div()
                                            .w(px(230.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Input::new(&self.history_search)
                                                        .h(px(26.0))
                                                        .text_size(px(12.0))
                                                        .cleanable(true),
                                                ),
                                            )
                                            .child(
                                                icon_button(
                                                    "codex-search-close",
                                                    "icons/close.svg",
                                                    12.0,
                                                    24.0,
                                                    true,
                                                )
                                                .on_click(cx.listener(|v, _, w, cx| {
                                                    v.search_open = false;
                                                    v.history_search
                                                        .update(cx, |i, cx| i.set_value("", w, cx));
                                                    v.focus(w, cx);
                                                    cx.notify();
                                                })),
                                            )
                                            .into_any_element()
                                    } else {
                                        div()
                                            .id("codex-search-history-btn")
                                            .h(px(26.0))
                                            .px(px(8.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .cursor_pointer()
                                            .text_size(px(12.5))
                                            .text_color(theme::ash())
                                            .hover(|s| {
                                                s.bg(theme::panel_hover()).text_color(theme::bone())
                                            })
                                            .on_click(cx.listener(|v, _, w, cx| {
                                                v.search_open = true;
                                                v.history_search
                                                    .update(cx, |i, cx| i.focus(w, cx));
                                                cx.notify();
                                            }))
                                            .child(icon_svg("icons/search.svg", 13.0, theme::ash()))
                                            .child("Search history")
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
                                                    .child("Ctrl K"),
                                            )
                                            .into_any_element()
                                    }),
                            )
                            .when_some(
                                match &self.catalog.threads_state {
                                    LoadState::Failed(error) => Some(error.clone()),
                                    _ => None,
                                },
                                |col, error| {
                                    col.child(
                                        detail_text(error)
                                            .text_size(px(12.5))
                                            .text_color(theme::error()),
                                    )
                                },
                            )
                            .when_some(self.catalog.history_error.clone(), |col, error| {
                                col.child(
                                    detail_text(error)
                                        .text_size(px(12.5))
                                        .text_color(theme::error()),
                                )
                            })
                            .child(
                                div()
                                    .id("codex-history")
                                    .debug_selector(|| "codex-history".into())
                                    .min_h_0()
                                    .track_scroll(&self.history_scroll)
                                    .max_h(px(300.0))
                                    .overflow_y_scroll()
                                    .border_t_1()
                                    .border_color(theme::edge_soft())
                                    .flex()
                                    .flex_col()
                                    .when(
                                        matches!(self.catalog.threads_state, LoadState::Loading)
                                            && visible_threads.is_empty(),
                                        |l| {
                                            l.child(
                                                div()
                                                    .py(px(18.0))
                                                    .text_size(px(12.5))
                                                    .text_color(theme::ash())
                                                    .child("Loading conversations…"),
                                            )
                                        },
                                    )
                                    .when(
                                        matches!(self.catalog.threads_state, LoadState::Ready)
                                            && visible_threads.is_empty(),
                                        |l| {
                                            l.child(
                                                div()
                                                    .py(px(18.0))
                                                    .text_size(px(12.5))
                                                    .text_color(theme::ash())
                                                    .child(if query.is_empty() {
                                                        "No recent conversations in this project yet. Start a new one below."
                                                    } else {
                                                        "No conversations match your search."
                                                    }),
                                            )
                                        },
                                    )
                                    .children(visible_threads.into_iter().enumerate().map(
                                        |(i, thread)| {
                                            let id = thread.id.clone();
                                            let name = thread.title.clone();
                                            let key_id = id.clone();
                                            let key_name = name.clone();
                                            let active = self.catalog.thread_id.as_deref()
                                                == Some(id.as_str());
                                            let loading = self
                                                .catalog
                                                .pending
                                                .as_ref()
                                                .is_some_and(|(pending, _)| *pending == id);
                                            let title: SharedString = if name.trim().is_empty() {
                                                "Untitled Codex chat".into()
                                            } else {
                                                name.clone().into()
                                            };
                                            let when = if loading {
                                                "Opening…".to_owned()
                                            } else {
                                                relative_time(thread.updated_at)
                                            };
                                            div()
                                                .id(("codex-history-row", i))
                                                .debug_selector(move || {
                                                    format!("codex-history-row-{}", i + 1)
                                                })
                                                .flex_shrink_0()
                                                .py(px(10.0))
                                                .px(px(8.0))
                                                .rounded(px(6.0))
                                                .border_b_1()
                                                .border_color(theme::tint(theme::edge(), 0.4))
                                                .flex()
                                                .items_center()
                                                .gap(px(10.0))
                                                .when(active, |r| r.bg(theme::selection()))
                                                .when(!busy, |r| {
                                                    r.tab_index(0)
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(theme::panel_hover()))
                                                        .focus_visible(|s| {
                                                            s.bg(theme::selection())
                                                        })
                                                        .on_key_down(cx.listener(
                                                            move |v, event: &KeyDownEvent, _, cx| {
                                                                if matches!(
                                                                    event.keystroke.key.as_str(),
                                                                    "enter" | "space"
                                                                ) {
                                                                    cx.stop_propagation();
                                                                    v.open_history(
                                                                        key_id.clone(),
                                                                        key_name.clone(),
                                                                        cx,
                                                                    );
                                                                }
                                                            },
                                                        ))
                                                        .on_click(cx.listener(move |v, _, _, cx| {
                                                            v.open_history(
                                                                id.clone(),
                                                                name.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                })
                                                .child(icon_svg(
                                                    "icons/history.svg",
                                                    13.5,
                                                    theme::git_ignored(),
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_size(px(13.5))
                                                        .text_color(theme::bone())
                                                        .child(title),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            detail_text(when)
                                                                .text_color(theme::git_ignored()),
                                                        )
                                                        .child(icon_svg(
                                                            if active {
                                                                "icons/check.svg"
                                                            } else {
                                                                "icons/chevron-right.svg"
                                                            },
                                                            13.0,
                                                            if active {
                                                                theme::focus()
                                                            } else {
                                                                theme::git_ignored()
                                                            },
                                                        )),
                                                )
                                        },
                                    )),
                            ),
                    ),
            )
    }
}

fn history_turns(entries: Vec<CodexHistoryEntry>, next: &mut u64) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for entry in entries {
        match entry.role {
            CodexRole::User => {
                *next += 1;
                turns.push(Turn::new(
                    *next,
                    entry.text,
                    Vec::new(),
                    false,
                    Status::Complete,
                ));
            }
            CodexRole::Assistant => {
                if turns.is_empty() {
                    *next += 1;
                    turns.push(Turn::new(*next, "", Vec::new(), false, Status::Complete));
                }
                if let Some(turn) = turns.last_mut() {
                    if !turn.answer.is_empty() {
                        turn.answer.push_str("\n\n");
                    }
                    turn.answer.push_str(&entry.text);
                }
            }
            CodexRole::Progress => {
                if turns.is_empty() {
                    *next += 1;
                    turns.push(Turn::new(*next, "", Vec::new(), false, Status::Complete));
                }
                if let Some(turn) = turns.last_mut() {
                    let idx = turn.activity.len();
                    turn.complete_progress(&format!("history-progress-{idx}"), &entry.text);
                }
            }
        }
    }
    turns
}

fn relative_time(timestamp: i64) -> String {
    if timestamp <= 0 {
        return "Saved".into();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64);
    let age = now.saturating_sub(timestamp).max(0);
    match age {
        0..=59 => "Just now".to_owned(),
        60..=3599 => format!("{}m ago", age / 60),
        3600..=86399 => format!("{}h ago", age / 3600),
        _ => format!("{}d ago", age / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_change_replaces_effort_with_that_models_default() {
        let mut catalog = Catalog::default();
        catalog.models = vec![
            CodexModel {
                id: "model-a".into(),
                label: "Model A".into(),
                efforts: vec![CodexEffort {
                    id: "high".into(),
                    label: "High".into(),
                }],
                default_effort: Some("high".into()),
                is_default: true,
            },
            CodexModel {
                id: "model-b".into(),
                label: "Model B".into(),
                efforts: vec![CodexEffort {
                    id: "low".into(),
                    label: "Low".into(),
                }],
                default_effort: Some("low".into()),
                is_default: false,
            },
        ];
        catalog.select_default();
        assert_eq!(catalog.selection.effort.as_deref(), Some("high"));
        catalog.select_model(Some("model-b".into()));
        assert_eq!(catalog.selection.model.as_deref(), Some("model-b"));
        assert_eq!(catalog.selection.effort.as_deref(), Some("low"));
        catalog.restore_selection(CodexSelection {
            model: Some("retired".into()),
            effort: Some("high".into()),
        });
        assert_eq!(catalog.selection, CodexSelection::default());
    }

    #[test]
    fn history_handles_multiple_assistant_items_and_truncated_prefix() {
        let mut next = 0;
        let turns = history_turns(
            vec![
                CodexHistoryEntry {
                    role: CodexRole::Assistant,
                    text: "Earlier answer".into(),
                },
                CodexHistoryEntry {
                    role: CodexRole::User,
                    text: "Follow up".into(),
                },
                CodexHistoryEntry {
                    role: CodexRole::Assistant,
                    text: "Part one".into(),
                },
                CodexHistoryEntry {
                    role: CodexRole::Assistant,
                    text: "Part two".into(),
                },
            ],
            &mut next,
        );
        assert_eq!(turns.len(), 2);
        assert!(turns[0].prompt.is_empty());
        assert_eq!(turns[1].answer, "Part one\n\nPart two");
        assert_eq!(next, 2);
    }
}
