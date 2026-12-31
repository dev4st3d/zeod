//! Shared interactive Question Box cards and Tasks/Subagents popovers
//! used by both the Antigravity and Codex panes.

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FontWeight, IntoElement,
    MouseButton, Rgba, SharedString, Stateful, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use serde_json::{Map, Value};

use crate::services::agy::protocol::{PlanEntry, PlanStatus, SubagentStatus};
use crate::services::elicitation::{
    ElicitationMode, ElicitationRequest, FormField, FormFieldKind, SelectOption, UserInputQuestion,
    UserInputRequest, validate_safe_external_url,
};
use crate::theme;
use crate::views::agy::state::{SubagentCounts, SubagentEntry};
use crate::views::controls::{
    ButtonVariant, FocusVisible, button, detail_text, icon_button, icon_svg, text_tooltip,
};

const OTHER_SENTINEL: &str = "__zeod_other__";

fn elem_id(name: String) -> ElementId {
    ElementId::Name(SharedString::from(name))
}

pub(crate) struct UserInputPromptState {
    pub(crate) request: UserInputRequest,
    pub(crate) selected: HashMap<String, String>,
    pub(crate) other_inputs: HashMap<String, Entity<InputState>>,
    pub(crate) error: Option<SharedString>,
}

impl UserInputPromptState {
    pub(crate) fn from_request(
        request: UserInputRequest,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut selected = HashMap::new();
        let mut other_inputs = HashMap::new();
        for q in &request.questions {
            if let Some(first) = q.options.first() {
                selected.insert(q.id.clone(), first.value.clone());
            } else if q.allow_other {
                selected.insert(q.id.clone(), OTHER_SENTINEL.to_owned());
            }
            if q.allow_other {
                let placeholder = if q.options.is_empty() {
                    if q.is_secret {
                        "Enter secret response…"
                    } else {
                        "Type your answer…"
                    }
                } else {
                    "Type a custom answer…"
                };
                let masked = q.is_secret;
                let input = cx.new(|cx| {
                    let state = InputState::new(window, cx).placeholder(placeholder);
                    if masked { state.masked(true) } else { state }
                });
                other_inputs.insert(q.id.clone(), input);
            }
        }
        Self {
            request,
            selected,
            other_inputs,
            error: None,
        }
    }

    pub(crate) fn build_answers(&self, cx: &App) -> Result<HashMap<String, Vec<String>>, String> {
        let mut answers = HashMap::new();
        for q in &self.request.questions {
            let choice = self.selected.get(&q.id).map(String::as_str);
            let value = match choice {
                Some(OTHER_SENTINEL) | None if q.allow_other => self
                    .other_inputs
                    .get(&q.id)
                    .map(|inp| inp.read(cx).value().trim().to_owned())
                    .unwrap_or_default(),
                Some(val) => val.to_owned(),
                None => String::new(),
            };
            if value.is_empty() {
                let label = if q.header.is_empty() {
                    &q.question
                } else {
                    &q.header
                };
                return Err(format!(
                    "Provide an answer for \"{label}\" before submitting."
                ));
            }
            answers.insert(q.id.clone(), vec![value]);
        }
        Ok(answers)
    }

    /// Format answers as a concise user reply for non-blocking quick-question prompts.
    pub(crate) fn format_reply_text(&self, cx: &App) -> Result<String, String> {
        let answers = self.build_answers(cx)?;
        if self.request.questions.len() == 1 {
            let q = &self.request.questions[0];
            if let Some(first) = answers.get(&q.id).and_then(|v| v.first()) {
                return Ok(first.clone());
            }
        }
        let mut lines = Vec::with_capacity(self.request.questions.len());
        for q in &self.request.questions {
            if let Some(vals) = answers.get(&q.id) {
                let label = if q.header.is_empty() {
                    &q.question
                } else {
                    &q.header
                };
                lines.push(format!("{label}: {}", vals.join(", ")));
            }
        }
        Ok(lines.join("\n"))
    }
}

pub(crate) struct ElicitationPromptState {
    pub(crate) request: ElicitationRequest,
    pub(crate) single_values: HashMap<String, String>,
    pub(crate) multi_values: HashMap<String, Vec<String>>,
    pub(crate) bool_values: HashMap<String, bool>,
    pub(crate) text_inputs: HashMap<String, Entity<InputState>>,
    pub(crate) error: Option<SharedString>,
}

impl ElicitationPromptState {
    pub(crate) fn from_request(
        request: ElicitationRequest,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut single_values = HashMap::new();
        let mut multi_values = HashMap::new();
        let mut bool_values = HashMap::new();
        let mut text_inputs = HashMap::new();

        if let ElicitationMode::Form { fields } = &request.mode {
            for field in fields {
                match &field.kind {
                    FormFieldKind::SingleSelect { options, default } => {
                        if let Some(def) = default
                            .clone()
                            .or_else(|| options.first().map(|o| o.value.clone()))
                        {
                            single_values.insert(field.key.clone(), def);
                        }
                    }
                    FormFieldKind::MultiSelect { default, .. } => {
                        multi_values.insert(field.key.clone(), default.clone());
                    }
                    FormFieldKind::Boolean { default } => {
                        bool_values.insert(field.key.clone(), *default);
                    }
                    FormFieldKind::Text {
                        default,
                        format,
                        is_secret,
                        ..
                    } => {
                        let initial = default.clone().unwrap_or_default();
                        let placeholder = match format.as_deref() {
                            Some("email") => "name@example.com",
                            Some("uri") => "https://…",
                            Some("date") => "YYYY-MM-DD",
                            Some("date-time") => "YYYY-MM-DDTHH:MM:SSZ",
                            _ => "Enter value…",
                        };
                        let secret = *is_secret;
                        let input = cx.new(|cx| {
                            let mut state = InputState::new(window, cx).placeholder(placeholder);
                            if secret {
                                state = state.masked(true);
                            }
                            if !initial.is_empty() {
                                state.set_value(initial, window, cx);
                            }
                            state
                        });
                        text_inputs.insert(field.key.clone(), input);
                    }
                    FormFieldKind::Number {
                        default,
                        integer,
                        min,
                        max,
                    } => {
                        let initial = default.clone().unwrap_or_default();
                        let placeholder = match (min, max) {
                            (Some(lo), Some(hi)) => format!("{lo} – {hi}"),
                            (Some(lo), None) => format!("≥ {lo}"),
                            (None, Some(hi)) => format!("≤ {hi}"),
                            (None, None) => {
                                if *integer {
                                    "Enter integer…".into()
                                } else {
                                    "Enter number…".into()
                                }
                            }
                        };
                        let input = cx.new(|cx| {
                            let mut state = InputState::new(window, cx).placeholder(placeholder);
                            if !initial.is_empty() {
                                state.set_value(initial, window, cx);
                            }
                            state
                        });
                        text_inputs.insert(field.key.clone(), input);
                    }
                }
            }
        }

        Self {
            request,
            single_values,
            multi_values,
            bool_values,
            text_inputs,
            error: None,
        }
    }

    pub(crate) fn build_content(&self, cx: &App) -> Result<Option<Map<String, Value>>, String> {
        let ElicitationMode::Form { fields } = &self.request.mode else {
            return Ok(None);
        };
        let mut out = Map::new();
        for field in fields {
            match &field.kind {
                FormFieldKind::SingleSelect { .. } => {
                    let val = self
                        .single_values
                        .get(&field.key)
                        .map(String::as_str)
                        .unwrap_or("")
                        .trim();
                    if val.is_empty() {
                        if field.required {
                            return Err(format!("Select an option for \"{}\".", field.label));
                        }
                    } else {
                        out.insert(field.key.clone(), Value::String(val.to_owned()));
                    }
                }
                FormFieldKind::MultiSelect {
                    min_items,
                    max_items,
                    ..
                } => {
                    let chosen = self
                        .multi_values
                        .get(&field.key)
                        .cloned()
                        .unwrap_or_default();
                    let min_req = min_items.unwrap_or(usize::from(field.required));
                    if chosen.len() < min_req {
                        return Err(format!(
                            "Select at least {min_req} option(s) for \"{}\".",
                            field.label
                        ));
                    }
                    if let Some(max) = max_items
                        && chosen.len() > *max
                    {
                        return Err(format!(
                            "Select at most {max} option(s) for \"{}\".",
                            field.label
                        ));
                    }
                    if !chosen.is_empty() || field.required {
                        out.insert(
                            field.key.clone(),
                            Value::Array(chosen.into_iter().map(Value::String).collect()),
                        );
                    }
                }
                FormFieldKind::Boolean { .. } => {
                    let checked = self.bool_values.get(&field.key).copied().unwrap_or(false);
                    out.insert(field.key.clone(), Value::Bool(checked));
                }
                FormFieldKind::Text {
                    min_length,
                    max_length,
                    ..
                } => {
                    let raw = self
                        .text_inputs
                        .get(&field.key)
                        .map(|inp| inp.read(cx).value().to_string())
                        .unwrap_or_default();
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        if field.required {
                            return Err(format!("Enter a value for \"{}\".", field.label));
                        }
                        continue;
                    }
                    let count = trimmed.chars().count();
                    if let Some(min) = min_length
                        && count < *min
                    {
                        return Err(format!(
                            "\"{}\" must be at least {min} character(s).",
                            field.label
                        ));
                    }
                    if let Some(max) = max_length
                        && count > *max
                    {
                        return Err(format!(
                            "\"{}\" must be at most {max} character(s).",
                            field.label
                        ));
                    }
                    out.insert(field.key.clone(), Value::String(trimmed.to_owned()));
                }
                FormFieldKind::Number {
                    integer, min, max, ..
                } => {
                    let raw = self
                        .text_inputs
                        .get(&field.key)
                        .map(|inp| inp.read(cx).value().trim().to_owned())
                        .unwrap_or_default();
                    if raw.is_empty() {
                        if field.required {
                            return Err(format!("Enter a number for \"{}\".", field.label));
                        }
                        continue;
                    }
                    let parsed: f64 = raw
                        .parse()
                        .map_err(|_| format!("\"{}\" must be a valid number.", field.label))?;
                    if !parsed.is_finite() {
                        return Err(format!("\"{}\" must be a finite number.", field.label));
                    }
                    if *integer && parsed.fract() != 0.0 {
                        return Err(format!("\"{}\" must be a whole number.", field.label));
                    }
                    if let Some(lo) = min
                        && parsed < *lo
                    {
                        return Err(format!("\"{}\" must be at least {lo}.", field.label));
                    }
                    if let Some(hi) = max
                        && parsed > *hi
                    {
                        return Err(format!("\"{}\" must be at most {hi}.", field.label));
                    }
                    let val = if *integer {
                        Value::Number(serde_json::Number::from(parsed as i64))
                    } else {
                        serde_json::Number::from_f64(parsed)
                            .map(Value::Number)
                            .ok_or_else(|| format!("\"{}\" must be a valid number.", field.label))?
                    };
                    out.insert(field.key.clone(), val);
                }
            }
        }
        Ok(Some(out))
    }
}

pub(crate) enum InteractivePrompt {
    UserInput(UserInputPromptState),
    QuickQuestions(UserInputPromptState),
    Elicitation(ElicitationPromptState),
}

impl InteractivePrompt {
    pub(crate) fn request_id(&self) -> &Value {
        match self {
            Self::UserInput(state) | Self::QuickQuestions(state) => &state.request.request_id,
            Self::Elicitation(state) => &state.request.request_id,
        }
    }

    pub(crate) fn elicitation_id(&self) -> Option<&str> {
        match self {
            Self::UserInput(_) | Self::QuickQuestions(_) => None,
            Self::Elicitation(state) => state.request.elicitation_id.as_deref(),
        }
    }

    pub(crate) fn is_blocking(&self) -> bool {
        !matches!(self, Self::QuickQuestions(_))
    }

    pub(crate) fn user_input_mut(&mut self) -> Option<&mut UserInputPromptState> {
        match self {
            Self::UserInput(state) | Self::QuickQuestions(state) => Some(state),
            Self::Elicitation(_) => None,
        }
    }
}

pub(crate) trait PromptHost: Sized {
    fn prompt_prefix(&self) -> &'static str;
    fn interactive_prompt_mut(&mut self, idx: usize) -> Option<&mut InteractivePrompt>;
    fn submit_interactive_prompt(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn dismiss_interactive_prompt(&mut self, idx: usize, cancel: bool, cx: &mut Context<Self>);
    fn open_prompt_url(&mut self, url: &str, cx: &mut Context<Self>);
}

/// Docked Question Box tray rendered directly above the composer so interactive questions
/// stand apart from the scrolling transcript and stay reachable while reading earlier output.
pub(crate) fn render_docked_prompts<V: PromptHost + 'static>(
    prompts: &[InteractivePrompt],
    host: &V,
    cx: &mut Context<V>,
) -> Option<Div> {
    if prompts.is_empty() {
        return None;
    }
    Some(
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
                    .pt(px(6.0))
                    .pb(px(2.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(
                        prompts
                            .iter()
                            .enumerate()
                            .map(|(idx, prompt)| render_interactive_prompt(idx, prompt, host, cx)),
                    ),
            ),
    )
}

pub(crate) fn render_interactive_prompt<V: PromptHost + 'static>(
    idx: usize,
    prompt: &InteractivePrompt,
    host: &V,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    match prompt {
        InteractivePrompt::UserInput(state) => render_user_input_card(idx, state, false, host, cx),
        InteractivePrompt::QuickQuestions(state) => {
            render_user_input_card(idx, state, true, host, cx)
        }
        InteractivePrompt::Elicitation(state) => render_elicitation_card(idx, state, host, cx),
    }
}

fn question_box_header<V: PromptHost + 'static>(
    prefix: &'static str,
    idx: usize,
    title: String,
    subtitle: Option<String>,
    cx: &mut Context<V>,
) -> Div {
    div()
        .flex_shrink_0()
        .px(px(14.0))
        .py(px(9.5))
        .border_b_1()
        .border_color(theme::tint(theme::edge(), 0.45))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .size(px(20.0))
                        .rounded(px(6.0))
                        .bg(theme::tint(theme::focus(), 0.14))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(icon_svg("icons/info.svg", 12.0, theme::focus())),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(12.5))
                        .text_color(theme::bone())
                        .truncate()
                        .child(title),
                )
                .when_some(subtitle, |row, sub| {
                    row.child(
                        detail_text(sub)
                            .flex_shrink_0()
                            .text_color(theme::git_ignored()),
                    )
                }),
        )
        .child(
            icon_button(
                elem_id(format!("{prefix}-prompt-close-{idx}")),
                "icons/close.svg",
                12.0,
                22.0,
                true,
            )
            .tooltip(text_tooltip("Dismiss"))
            .on_click(cx.listener(move |v, _, _, cx| {
                v.dismiss_interactive_prompt(idx, true, cx);
            })),
        )
}

fn render_user_input_card<V: PromptHost + 'static>(
    idx: usize,
    state: &UserInputPromptState,
    is_quick: bool,
    host: &V,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let prefix = host.prompt_prefix();
    let count = state.request.questions.len();
    let title = if count == 1 {
        "Question".to_owned()
    } else {
        format!("{count} questions")
    };
    let subtitle = if is_quick {
        Some("Choose an answer to reply".to_owned())
    } else {
        Some("Select an option to continue".to_owned())
    };
    let submit_label = if is_quick { "Send answer" } else { "Submit" };
    let dismiss_label = if is_quick { "Dismiss" } else { "Skip" };

    div()
        .id(elem_id(format!("{prefix}-user-input-{idx}")))
        .debug_selector(move || format!("{prefix}-user-input-{idx}"))
        .flex_shrink_0()
        .w_full()
        .rounded(px(14.0))
        .bg(theme::panel_lift())
        .border_1()
        .border_color(theme::tint(theme::focus(), 0.45))
        .shadow_md()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(question_box_header(prefix, idx, title, subtitle, cx))
        .child(
            div()
                .id(elem_id(format!("{prefix}-user-input-body-{idx}")))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .px(px(14.0))
                .py(px(12.0))
                .flex()
                .flex_col()
                .gap(px(14.0))
                .children(
                    state
                        .request
                        .questions
                        .iter()
                        .enumerate()
                        .map(|(qi, q)| render_user_input_question(idx, qi, q, state, prefix, cx)),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .px(px(14.0))
                .py(px(9.0))
                .border_t_1()
                .border_color(theme::tint(theme::edge(), 0.45))
                .bg(theme::tint(theme::floor(), 0.45))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when_some(state.error.clone(), |slot, err| {
                            slot.child(detail_text(err).text_color(theme::error()))
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            button(
                                elem_id(format!("{prefix}-ui-skip-{idx}")),
                                dismiss_label,
                                ButtonVariant::Quiet,
                                28.0,
                                10.0,
                                true,
                            )
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    v.dismiss_interactive_prompt(idx, true, cx);
                                },
                            )),
                        )
                        .child(
                            button(
                                elem_id(format!("{prefix}-ui-submit-{idx}")),
                                submit_label,
                                ButtonVariant::Primary,
                                28.0,
                                12.0,
                                true,
                            )
                            .debug_selector(move || format!("{prefix}-ui-submit-{idx}"))
                            .on_click(cx.listener(
                                move |v, _, w, cx| {
                                    v.submit_interactive_prompt(idx, w, cx);
                                },
                            )),
                        ),
                ),
        )
}

fn render_user_input_question<V: PromptHost + 'static>(
    idx: usize,
    qi: usize,
    q: &UserInputQuestion,
    state: &UserInputPromptState,
    prefix: &'static str,
    cx: &mut Context<V>,
) -> Div {
    let selected = state.selected.get(&q.id).map(String::as_str);
    let show_other_input =
        q.allow_other && (q.options.is_empty() || selected == Some(OTHER_SENTINEL));
    let show_header = !q.header.is_empty() && q.header != q.question;

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.5))
                .when(show_header, |col| {
                    col.child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::focus())
                            .child(q.header.clone()),
                    )
                })
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::bone())
                        .child(q.question.clone()),
                ),
        )
        .when(!q.options.is_empty(), |col| {
            let other_idx = q.options.len() + 1;
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .children(q.options.iter().enumerate().map(|(oi, opt)| {
                        let active = selected == Some(opt.value.as_str());
                        let qid = q.id.clone();
                        let val = opt.value.clone();
                        render_radio_option(
                            elem_id(format!("{prefix}-ui-opt-{idx}-{qi}-{oi}")),
                            Some(oi + 1),
                            opt,
                            active,
                            cx.listener(move |v, _, _, cx| {
                                if let Some(st) = v
                                    .interactive_prompt_mut(idx)
                                    .and_then(|p| p.user_input_mut())
                                {
                                    st.selected.insert(qid.clone(), val.clone());
                                    st.error = None;
                                    cx.notify();
                                }
                            }),
                        )
                    }))
                    .when(q.allow_other, |list| {
                        let active = selected == Some(OTHER_SENTINEL);
                        let qid = q.id.clone();
                        let other_opt = SelectOption {
                            value: OTHER_SENTINEL.into(),
                            label: "Other".into(),
                            description: Some("Type a custom answer".into()),
                        };
                        list.child(render_radio_option(
                            elem_id(format!("{prefix}-ui-other-{idx}-{qi}")),
                            Some(other_idx),
                            &other_opt,
                            active,
                            cx.listener(move |v, _, _, cx| {
                                if let Some(st) = v
                                    .interactive_prompt_mut(idx)
                                    .and_then(|p| p.user_input_mut())
                                {
                                    st.selected.insert(qid.clone(), OTHER_SENTINEL.to_owned());
                                    st.error = None;
                                    cx.notify();
                                }
                            }),
                        ))
                    }),
            )
        })
        .when(show_other_input, |col| {
            if let Some(input) = state.other_inputs.get(&q.id) {
                col.child(
                    div()
                        .pt(px(2.0))
                        .child(Input::new(input).h(px(32.0)).text_size(px(12.5))),
                )
            } else {
                col
            }
        })
}

fn render_elicitation_card<V: PromptHost + 'static>(
    idx: usize,
    state: &ElicitationPromptState,
    host: &V,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let prefix = host.prompt_prefix();
    let req = &state.request;

    let (body, footer_actions): (AnyElement, Vec<AnyElement>) =
        match &req.mode {
            ElicitationMode::Url { url } => {
                let safe_url = validate_safe_external_url(url).map(str::to_owned);
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .p(px(9.0))
                            .rounded(px(8.0))
                            .bg(theme::floor())
                            .border_1()
                            .border_color(theme::tint(theme::edge(), 0.55))
                            .font_family(theme::mono())
                            .text_size(px(11.5))
                            .text_color(theme::bone())
                            .child(url.clone()),
                    )
                    .when(safe_url.is_none(), |col| {
                        col.child(
                            detail_text("Blocked non-HTTP(S) link for safety.")
                                .text_color(theme::error()),
                        )
                    })
                    .into_any_element();

                let mut actions = Vec::new();
                actions.push(
                    button(
                        elem_id(format!("{prefix}-el-cancel-{idx}")),
                        "Cancel",
                        ButtonVariant::Quiet,
                        28.0,
                        10.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.dismiss_interactive_prompt(idx, true, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    button(
                        elem_id(format!("{prefix}-el-decline-{idx}")),
                        "Decline",
                        ButtonVariant::Danger,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.dismiss_interactive_prompt(idx, false, cx);
                    }))
                    .into_any_element(),
                );
                if let Some(target) = safe_url {
                    actions.push(
                        button(
                            elem_id(format!("{prefix}-el-open-{idx}")),
                            "Open link",
                            ButtonVariant::Secondary,
                            28.0,
                            12.0,
                            true,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.open_prompt_url(&target, cx);
                        }))
                        .into_any_element(),
                    );
                }
                actions.push(
                    button(
                        elem_id(format!("{prefix}-el-continue-{idx}")),
                        "Continue",
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.submit_interactive_prompt(idx, w, cx);
                    }))
                    .into_any_element(),
                );
                (body, actions)
            }
            ElicitationMode::Form { fields } => {
                let body =
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .children(fields.iter().enumerate().map(|(fi, field)| {
                            render_form_field(idx, fi, field, state, prefix, cx)
                        }))
                        .into_any_element();

                let actions = vec![
                    button(
                        elem_id(format!("{prefix}-el-cancel-{idx}")),
                        "Cancel",
                        ButtonVariant::Quiet,
                        28.0,
                        10.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.dismiss_interactive_prompt(idx, true, cx);
                    }))
                    .into_any_element(),
                    button(
                        elem_id(format!("{prefix}-el-decline-{idx}")),
                        "Decline",
                        ButtonVariant::Secondary,
                        28.0,
                        12.0,
                        true,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.dismiss_interactive_prompt(idx, false, cx);
                    }))
                    .into_any_element(),
                    button(
                        elem_id(format!("{prefix}-el-submit-{idx}")),
                        if fields.is_empty() {
                            "Accept"
                        } else {
                            "Submit"
                        },
                        ButtonVariant::Primary,
                        28.0,
                        12.0,
                        true,
                    )
                    .debug_selector(move || format!("{prefix}-el-submit-{idx}"))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.submit_interactive_prompt(idx, w, cx);
                    }))
                    .into_any_element(),
                ];
                (body, actions)
            }
        };

    div()
        .id(elem_id(format!("{prefix}-elicitation-{idx}")))
        .debug_selector(move || format!("{prefix}-elicitation-{idx}"))
        .flex_shrink_0()
        .w_full()
        .rounded(px(14.0))
        .bg(theme::panel_lift())
        .border_1()
        .border_color(theme::tint(theme::focus(), 0.45))
        .shadow_md()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(question_box_header(
            prefix,
            idx,
            req.title.clone(),
            None,
            cx,
        ))
        .child(
            div()
                .id(elem_id(format!("{prefix}-elicitation-body-{idx}")))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .px(px(14.0))
                .py(px(12.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .when(!req.message.is_empty(), |card| {
                    card.child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(19.0))
                            .text_color(theme::bone())
                            .child(req.message.clone()),
                    )
                })
                .child(body),
        )
        .child(
            div()
                .flex_shrink_0()
                .px(px(14.0))
                .py(px(9.0))
                .border_t_1()
                .border_color(theme::tint(theme::edge(), 0.45))
                .bg(theme::tint(theme::floor(), 0.45))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when_some(state.error.clone(), |slot, err| {
                            slot.child(detail_text(err).text_color(theme::error()))
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .children(footer_actions),
                ),
        )
}

fn render_form_field<V: PromptHost + 'static>(
    idx: usize,
    fi: usize,
    field: &FormField,
    state: &ElicitationPromptState,
    prefix: &'static str,
    cx: &mut Context<V>,
) -> Div {
    let header = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::bone())
                        .child(field.label.clone()),
                )
                .when(field.required, |row| {
                    row.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme::focus())
                            .child("*"),
                    )
                }),
        )
        .when_some(field.description.clone(), |col, desc| {
            col.child(detail_text(desc).text_color(theme::git_ignored()))
        });

    let control: AnyElement = match &field.kind {
        FormFieldKind::SingleSelect { options, .. } => {
            let current = state.single_values.get(&field.key).map(String::as_str);
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .children(options.iter().enumerate().map(|(oi, opt)| {
                    let active = current == Some(opt.value.as_str());
                    let key = field.key.clone();
                    let val = opt.value.clone();
                    render_radio_option(
                        elem_id(format!("{prefix}-el-s-{idx}-{fi}-{oi}")),
                        Some(oi + 1),
                        opt,
                        active,
                        cx.listener(move |v, _, _, cx| {
                            if let Some(InteractivePrompt::Elicitation(st)) =
                                v.interactive_prompt_mut(idx)
                            {
                                st.single_values.insert(key.clone(), val.clone());
                                st.error = None;
                                cx.notify();
                            }
                        }),
                    )
                }))
                .into_any_element()
        }
        FormFieldKind::MultiSelect { options, .. } => {
            let chosen = state.multi_values.get(&field.key);
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .children(options.iter().enumerate().map(|(oi, opt)| {
                    let active = chosen.is_some_and(|list| list.contains(&opt.value));
                    let key = field.key.clone();
                    let val = opt.value.clone();
                    render_checkbox_option(
                        elem_id(format!("{prefix}-el-m-{idx}-{fi}-{oi}")),
                        Some(oi + 1),
                        opt,
                        active,
                        cx.listener(move |v, _, _, cx| {
                            if let Some(InteractivePrompt::Elicitation(st)) =
                                v.interactive_prompt_mut(idx)
                            {
                                let entry = st.multi_values.entry(key.clone()).or_default();
                                if let Some(pos) = entry.iter().position(|x| x == &val) {
                                    entry.remove(pos);
                                } else {
                                    entry.push(val.clone());
                                }
                                st.error = None;
                                cx.notify();
                            }
                        }),
                    )
                }))
                .into_any_element()
        }
        FormFieldKind::Boolean { .. } => {
            let enabled = state.bool_values.get(&field.key).copied().unwrap_or(false);
            let key = field.key.clone();
            div()
                .id(elem_id(format!("{prefix}-el-b-{idx}-{fi}")))
                .tab_index(0)
                .cursor_pointer()
                .px(px(10.0))
                .py(px(7.5))
                .rounded(px(8.0))
                .bg(if enabled {
                    theme::selection()
                } else {
                    theme::floor()
                })
                .border_1()
                .border_color(if enabled {
                    theme::focus()
                } else {
                    theme::tint(theme::edge(), 0.55)
                })
                .flex()
                .items_center()
                .justify_between()
                .hover(|s| s.bg(theme::panel_hover()))
                .focus_visible(|s| s.border_color(theme::focus()))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(InteractivePrompt::Elicitation(st)) = v.interactive_prompt_mut(idx)
                    {
                        let slot = st.bool_values.entry(key.clone()).or_insert(false);
                        *slot = !*slot;
                        st.error = None;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(if enabled { theme::bone() } else { theme::ash() })
                        .child(if enabled { "Enabled" } else { "Disabled" }),
                )
                .child(
                    div()
                        .w(px(32.0))
                        .h(px(18.0))
                        .p(px(2.0))
                        .rounded(px(9.0))
                        .bg(if enabled {
                            theme::focus()
                        } else {
                            theme::edge()
                        })
                        .flex()
                        .items_center()
                        .when(enabled, |el| el.justify_end())
                        .child(div().size(px(14.0)).rounded_full().bg(if enabled {
                            theme::on_accent()
                        } else {
                            theme::ash()
                        })),
                )
                .into_any_element()
        }
        FormFieldKind::Text { .. } | FormFieldKind::Number { .. } => {
            if let Some(input) = state.text_inputs.get(&field.key) {
                div()
                    .child(Input::new(input).h(px(32.0)).text_size(px(12.5)))
                    .into_any_element()
            } else {
                div().into_any_element()
            }
        }
    };

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(header)
        .child(control)
}

fn render_radio_option(
    id: impl Into<ElementId>,
    index: Option<usize>,
    opt: &SelectOption,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .cursor_pointer()
        .px(px(10.0))
        .py(px(7.5))
        .rounded(px(8.0))
        .bg(if selected {
            theme::selection()
        } else {
            theme::floor()
        })
        .border_1()
        .border_color(if selected {
            theme::focus()
        } else {
            theme::tint(theme::edge(), 0.55)
        })
        .hover(|s| s.bg(theme::panel_hover()))
        .focus_visible(|s| s.border_color(theme::focus()))
        .on_click(on_click)
        .flex()
        .items_start()
        .gap(px(9.0))
        .child(
            div()
                .mt(px(3.0))
                .size(px(13.0))
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    theme::focus()
                } else {
                    theme::ash()
                })
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .when(selected, |dot| {
                    dot.child(div().size(px(6.5)).rounded_full().bg(theme::focus()))
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.5))
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(theme::bone())
                        .child(opt.label.clone()),
                )
                .when_some(opt.description.clone(), |col, desc| {
                    col.child(detail_text(desc).text_color(if selected {
                        theme::ash()
                    } else {
                        theme::git_ignored()
                    }))
                }),
        )
        .when_some(index, |row, num| {
            row.child(
                div()
                    .mt(px(1.5))
                    .flex_shrink_0()
                    .min_w(px(18.0))
                    .h(px(18.0))
                    .px(px(4.0))
                    .rounded(px(4.0))
                    .bg(if selected {
                        theme::tint(theme::focus(), 0.16)
                    } else {
                        theme::tint(theme::edge(), 0.35)
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(theme::mono())
                    .text_size(px(10.0))
                    .text_color(if selected {
                        theme::focus()
                    } else {
                        theme::git_ignored()
                    })
                    .child(num.to_string()),
            )
        })
}

fn render_checkbox_option(
    id: impl Into<ElementId>,
    index: Option<usize>,
    opt: &SelectOption,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .cursor_pointer()
        .px(px(10.0))
        .py(px(7.5))
        .rounded(px(8.0))
        .bg(if selected {
            theme::selection()
        } else {
            theme::floor()
        })
        .border_1()
        .border_color(if selected {
            theme::focus()
        } else {
            theme::tint(theme::edge(), 0.55)
        })
        .hover(|s| s.bg(theme::panel_hover()))
        .focus_visible(|s| s.border_color(theme::focus()))
        .on_click(on_click)
        .flex()
        .items_start()
        .gap(px(9.0))
        .child(
            div()
                .mt(px(2.5))
                .size(px(14.0))
                .rounded(px(3.5))
                .border_1()
                .border_color(if selected {
                    theme::focus()
                } else {
                    theme::ash()
                })
                .bg(if selected {
                    theme::focus()
                } else {
                    gpui::transparent_black().into()
                })
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .when(selected, |box_| {
                    box_.child(icon_svg("icons/check.svg", 10.0, theme::on_accent()))
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.5))
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(theme::bone())
                        .child(opt.label.clone()),
                )
                .when_some(opt.description.clone(), |col, desc| {
                    col.child(detail_text(desc).text_color(if selected {
                        theme::ash()
                    } else {
                        theme::git_ignored()
                    }))
                }),
        )
        .when_some(index, |row, num| {
            row.child(
                div()
                    .mt(px(1.5))
                    .flex_shrink_0()
                    .min_w(px(18.0))
                    .h(px(18.0))
                    .px(px(4.0))
                    .rounded(px(4.0))
                    .bg(if selected {
                        theme::tint(theme::focus(), 0.16)
                    } else {
                        theme::tint(theme::edge(), 0.35)
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(theme::mono())
                    .text_size(px(10.0))
                    .text_color(if selected {
                        theme::focus()
                    } else {
                        theme::git_ignored()
                    })
                    .child(num.to_string()),
            )
        })
}

/// Header pill button used for Tasks and Subagents in both AGY and Codex panes.
pub(crate) fn rail_pill(
    id: &'static str,
    icon: &'static str,
    label: String,
    open: bool,
    accent: bool,
    status_dot: Option<Rgba>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .bg(if open {
            theme::selection()
        } else {
            theme::floor()
        })
        .border_1()
        .border_color(if open {
            theme::focus()
        } else if accent {
            theme::tint(theme::focus(), 0.55)
        } else {
            theme::edge()
        })
        .flex()
        .items_center()
        .gap(px(5.5))
        .cursor_pointer()
        .tab_index(0)
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if accent || open {
            theme::bone()
        } else {
            theme::ash()
        })
        .hover(|s| s.bg(theme::panel_hover()))
        .focus_visible(|s| s.border_color(theme::focus()))
        .on_click(on_click)
        .child(icon_svg(
            icon,
            13.0,
            if accent || open {
                theme::focus()
            } else {
                theme::ash()
            },
        ))
        .when_some(status_dot, |el, dot_color| {
            el.child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(dot_color)
                    .flex_shrink_0(),
            )
        })
        .child(label)
        .child(icon_svg(
            if open {
                "icons/chevron-up.svg"
            } else {
                "icons/chevron-down.svg"
            },
            11.0,
            theme::ash(),
        ))
}

/// Concise label and status dot for the Subagents header pill.
pub(crate) fn subagents_pill_meta(counts: SubagentCounts) -> (String, Option<Rgba>) {
    let label = if counts.active > 0 && counts.active == counts.total {
        format!("Subagents · {} active", counts.active)
    } else if counts.active > 0 {
        format!("Subagents {}/{} active", counts.active, counts.total)
    } else if counts.failed > 0 {
        format!("Subagents {} · {} failed", counts.total, counts.failed)
    } else {
        format!("Subagents {}", counts.total)
    };
    let dot = if counts.active > 0 {
        Some(theme::focus())
    } else if counts.failed > 0 {
        Some(theme::error())
    } else {
        None
    };
    (label, dot)
}

/// Compact inline live step chip rendered beside the `Working` status bar when a plan is active.
pub(crate) fn active_plan_step_summary(plan: &[PlanEntry]) -> Option<String> {
    if plan.is_empty() {
        return None;
    }
    let total = plan.len();
    if let Some((idx, step)) = plan
        .iter()
        .enumerate()
        .find(|(_, e)| e.status == PlanStatus::InProgress)
    {
        return Some(format!("Step {}/{total}: {}", idx + 1, step.content));
    }
    let done = plan
        .iter()
        .filter(|e| e.status == PlanStatus::Completed)
        .count();
    Some(format!("{done}/{total} steps complete"))
}

pub(crate) fn render_live_step_chip(
    id: impl Into<ElementId>,
    summary: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .max_w(px(360.0))
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(4.0))
        .bg(theme::tint(theme::focus(), 0.1))
        .border_1()
        .border_color(theme::tint(theme::focus(), 0.25))
        .cursor_pointer()
        .tab_index(0)
        .hover(|s| s.bg(theme::tint(theme::focus(), 0.18)))
        .focus_visible(|s| s.border_color(theme::focus()))
        .on_click(on_click)
        .flex()
        .items_center()
        .gap(px(5.0))
        .child(icon_svg("icons/checklist.svg", 11.0, theme::focus()))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(11.0))
                .text_color(theme::ash())
                .child(summary),
        )
}

/// Shared floating right-rail Tasks popover card.
pub(crate) fn render_tasks_popover(
    prefix: &'static str,
    plan: &[PlanEntry],
    explanation: Option<&str>,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let total = plan.len();
    let done = plan
        .iter()
        .filter(|e| e.status == PlanStatus::Completed)
        .count();
    let all_done = total > 0 && done == total;
    let header_meta = (total > 0).then(|| {
        (
            if all_done {
                format!("{done}/{total} done")
            } else {
                format!("{done}/{total}")
            },
            if all_done {
                theme::success()
            } else {
                theme::git_ignored()
            },
            None,
        )
    });

    popover_frame(prefix, "tasks-card", "Tasks", header_meta, 324.0, on_close)
        .debug_selector(move || format!("{prefix}-tasks-card"))
        .max_w_full()
        .min_h_0()
        .max_h(px(380.0))
        .overflow_hidden()
        .when(total > 1 || (total == 1 && !all_done), |card| {
            card.child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .px(px(14.0))
                    .pt(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .children(plan.iter().map(|step| {
                        let color = match step.status {
                            PlanStatus::Completed => theme::success(),
                            PlanStatus::InProgress => theme::focus(),
                            PlanStatus::Failed => theme::error(),
                            PlanStatus::Pending | PlanStatus::Skipped => {
                                theme::tint(theme::edge(), 0.7)
                            }
                        };
                        div().flex_1().h(px(2.5)).rounded_full().bg(color)
                    })),
            )
        })
        .when_some(
            explanation
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            |card, note| {
                card.child(
                    div()
                        .flex_shrink_0()
                        .px(px(14.0))
                        .pt(px(8.0))
                        .child(detail_text(note).text_color(theme::git_ignored())),
                )
            },
        )
        .child(
            div()
                .id(elem_id(format!("{prefix}-tasks-body")))
                .min_h_0()
                .overflow_y_scroll()
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .px(px(10.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .when(plan.is_empty(), |c| {
                    c.child(
                        div()
                            .px(px(4.0))
                            .py(px(6.0))
                            .child(detail_text("No steps reported yet.")),
                    )
                })
                .children(plan.iter().map(|step| {
                    let is_active = step.status == PlanStatus::InProgress;
                    let (icon_el, text_color, weight): (AnyElement, Rgba, FontWeight) = match step
                        .status
                    {
                        PlanStatus::Completed => (
                            icon_svg("icons/check.svg", 12.0, theme::success()).into_any_element(),
                            theme::ash(),
                            FontWeight::NORMAL,
                        ),
                        PlanStatus::InProgress => (
                            div()
                                .size(px(13.0))
                                .rounded_full()
                                .bg(theme::tint(theme::focus(), 0.18))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(div().size(px(6.0)).rounded_full().bg(theme::focus()))
                                .into_any_element(),
                            theme::bone(),
                            FontWeight::MEDIUM,
                        ),
                        PlanStatus::Failed => (
                            icon_svg("icons/circle-x.svg", 12.0, theme::error()).into_any_element(),
                            theme::error(),
                            FontWeight::MEDIUM,
                        ),
                        PlanStatus::Skipped => (
                            icon_svg("icons/minus.svg", 11.0, theme::git_ignored())
                                .into_any_element(),
                            theme::git_ignored(),
                            FontWeight::NORMAL,
                        ),
                        PlanStatus::Pending => (
                            div()
                                .size(px(10.0))
                                .rounded_full()
                                .border_1()
                                .border_color(theme::git_ignored())
                                .into_any_element(),
                            theme::ash(),
                            FontWeight::NORMAL,
                        ),
                    };
                    div()
                        .px(px(6.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .when(is_active, |row| row.bg(theme::tint(theme::focus(), 0.08)))
                        .flex()
                        .items_start()
                        .gap(px(8.0))
                        .child(
                            div()
                                .mt(px(2.5))
                                .size(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(icon_el),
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
                })),
        )
}

/// Shared floating right-rail Subagents popover card with expandable subagent output.
pub(crate) fn render_subagents_popover<V: 'static>(
    prefix: &'static str,
    counts: SubagentCounts,
    ordered: &[&SubagentEntry],
    expanded_ids: &HashSet<String>,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_toggle_output: impl Fn(&mut V, String, &mut Context<V>) + Copy + 'static,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    const MAX_PER_ITEM_SEGMENTS: usize = 24;

    let header_meta = (counts.total > 0).then(|| {
        if counts.active > 0 {
            let label = match counts.inactive_summary() {
                Some(rest) => format!("{} active · {rest}", counts.active),
                None => format!("{} active", counts.active),
            };
            (label, theme::bone(), Some(theme::focus()))
        } else if counts.failed > 0 {
            let label = counts
                .inactive_summary()
                .unwrap_or_else(|| format!("{} failed", counts.failed));
            (label, theme::error(), None)
        } else if counts.completed == counts.total {
            (
                format!("{} done", counts.completed),
                theme::git_ignored(),
                None,
            )
        } else {
            let label = counts
                .inactive_summary()
                .unwrap_or_else(|| format!("{} total", counts.total));
            (label, theme::git_ignored(), None)
        }
    });

    let show_bar = counts.total > 1 || counts.active > 0;
    let multiple_groups = ordered.chunk_by(|a, b| a.status == b.status).count() > 1;

    popover_frame(
        prefix,
        "subagents-card",
        "Subagents",
        header_meta,
        360.0,
        on_close,
    )
    .debug_selector(move || format!("{prefix}-subagents-card"))
    .max_w_full()
    .min_h_0()
    .max_h(px(400.0))
    .overflow_hidden()
    .when(show_bar, |card| {
        card.child(
            div()
                .flex_shrink_0()
                .w_full()
                .px(px(14.0))
                .pt(px(10.0))
                .flex()
                .items_center()
                .gap(px(2.5))
                .when(counts.total <= MAX_PER_ITEM_SEGMENTS, |bar| {
                    bar.children(ordered.iter().map(|sub| {
                        div()
                            .flex_1()
                            .h(px(2.5))
                            .rounded_full()
                            .bg(subagent_bar_color(sub.status))
                    }))
                })
                .when(counts.total > MAX_PER_ITEM_SEGMENTS, |bar| {
                    bar.children(
                        [
                            (counts.active, SubagentStatus::Active),
                            (counts.failed, SubagentStatus::Failed),
                            (counts.completed, SubagentStatus::Completed),
                            (counts.stopped, SubagentStatus::Stopped),
                        ]
                        .into_iter()
                        .filter(|(count, _)| *count > 0)
                        .map(|(count, status)| {
                            div()
                                .w(gpui::relative(count as f32 / counts.total as f32))
                                .min_w(px(4.0))
                                .h(px(2.5))
                                .rounded_full()
                                .bg(subagent_bar_color(status))
                        }),
                    )
                }),
        )
    })
    .child(
        div()
            .id(elem_id(format!("{prefix}-subagents-body")))
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .px(px(8.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(if multiple_groups { 10.0 } else { 4.0 }))
            .when(ordered.is_empty(), |c| {
                c.child(div().px(px(6.0)).py(px(6.0)).child(detail_text(
                    "No subagents have been launched in this session.",
                )))
            })
            .children(ordered.chunk_by(|a, b| a.status == b.status).map(|group| {
                let status = group[0].status;
                let section_label = format!("{} · {}", status.section_title(), group.len());
                let header_color = match status {
                    SubagentStatus::Active => theme::focus(),
                    SubagentStatus::Failed => theme::error(),
                    SubagentStatus::Completed | SubagentStatus::Stopped => theme::git_ignored(),
                };
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .when(multiple_groups, |col| {
                        col.child(
                            div()
                                .px(px(8.0))
                                .pt(px(2.0))
                                .pb(px(1.0))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(header_color)
                                .child(section_label),
                        )
                    })
                    .children(group.iter().map(|sub| {
                        let is_expanded = expanded_ids.contains(&sub.id);
                        render_subagent_row(prefix, sub, is_expanded, on_toggle_output, cx)
                    }))
            })),
    )
}

fn subagent_bar_color(status: SubagentStatus) -> Rgba {
    match status {
        SubagentStatus::Active => theme::focus(),
        SubagentStatus::Failed => theme::error(),
        SubagentStatus::Completed => theme::tint(theme::success(), 0.72),
        SubagentStatus::Stopped => theme::tint(theme::edge(), 0.8),
    }
}

fn render_subagent_row<V: 'static>(
    prefix: &'static str,
    sub: &SubagentEntry,
    is_expanded: bool,
    on_toggle_output: impl Fn(&mut V, String, &mut Context<V>) + Copy + 'static,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let is_active = sub.status == SubagentStatus::Active;
    let is_failed = sub.status == SubagentStatus::Failed;
    let (row_bg, row_border, role_color, detail_color) = match sub.status {
        SubagentStatus::Active => (
            theme::tint(theme::focus(), 0.08),
            Some(theme::tint(theme::focus(), 0.28)),
            theme::bone(),
            theme::ash(),
        ),
        SubagentStatus::Failed => (
            theme::error_wash(),
            Some(theme::tint(theme::error(), 0.34)),
            theme::bone(),
            theme::ash(),
        ),
        SubagentStatus::Completed => (
            gpui::transparent_black().into(),
            None,
            theme::bone(),
            theme::git_ignored(),
        ),
        SubagentStatus::Stopped => (
            gpui::transparent_black().into(),
            None,
            theme::ash(),
            theme::git_ignored(),
        ),
    };
    let model = sub.model.as_deref().filter(|s| !s.is_empty());
    let reasoning = sub.reasoning.as_deref().filter(|s| !s.is_empty());
    let agent_type = sub.agent_type.as_deref().filter(|s| !s.is_empty());
    let has_model_chip = model.is_some() || reasoning.is_some();
    let has_meta_row = has_model_chip || agent_type.is_some();
    let duration = sub.display_duration();
    let has_detail = !sub.detail.is_empty();
    let has_output = sub
        .output
        .as_deref()
        .is_some_and(|out| !out.trim().is_empty());
    let mut tooltip_head = format!("{} ({})", sub.role, sub.status.label());
    if let Some(m) = model {
        tooltip_head.push_str(" · ");
        tooltip_head.push_str(m);
    }
    if let Some(r) = reasoning {
        tooltip_head.push_str(" · ");
        tooltip_head.push_str(r);
    }
    if let Some(t) = agent_type {
        tooltip_head.push_str(" · ");
        tooltip_head.push_str(t);
    }
    let tooltip_text = if has_detail {
        format!("{tooltip_head}\n{}", sub.detail)
    } else {
        tooltip_head
    };
    let row_id = sub.id.clone();
    let meta_id = sub.id.clone();
    let toggle_id = sub.id.clone();
    let model_text = model.map(str::to_owned);
    let reasoning_text = reasoning.map(str::to_owned);
    let agent_type_text = agent_type.map(str::to_owned);

    let status_icon: AnyElement = match sub.status {
        SubagentStatus::Active => div()
            .size(px(14.0))
            .rounded_full()
            .bg(theme::tint(theme::focus(), 0.18))
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(6.5)).rounded_full().bg(theme::focus()))
            .into_any_element(),
        SubagentStatus::Failed => {
            icon_svg("icons/circle-x.svg", 12.5, theme::error()).into_any_element()
        }
        SubagentStatus::Completed => {
            icon_svg("icons/check.svg", 12.5, theme::success()).into_any_element()
        }
        SubagentStatus::Stopped => {
            icon_svg("icons/stop-square.svg", 10.5, theme::git_ignored()).into_any_element()
        }
    };

    div()
        .id(elem_id(format!(
            "{prefix}-subagent-row-{}",
            sub.created_seq
        )))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(if is_active || is_failed { 7.5 } else { 6.5 }))
        .rounded(px(8.0))
        .bg(if is_expanded && row_border.is_none() {
            theme::tint(theme::panel_hover(), 0.55)
        } else {
            row_bg
        })
        .border_1()
        .border_color(row_border.unwrap_or_else(|| gpui::transparent_black().into()))
        .when(has_output, |row| {
            row.tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(theme::panel_hover()))
                .focus_visible(|s| s.border_color(theme::focus()))
                .on_click(cx.listener(move |v, _, _, cx| {
                    on_toggle_output(v, toggle_id.clone(), cx);
                }))
        })
        .when(!has_output && row_border.is_none(), |row| {
            row.hover(|s| s.bg(theme::tint(theme::panel_hover(), 0.5)))
        })
        .flex()
        .flex_col()
        .gap(px(4.0))
        .tooltip(text_tooltip(tooltip_text))
        .child(
            div()
                .debug_selector(move || format!("{prefix}-subagent-{row_id}"))
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .size(px(15.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(status_icon),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(if is_active || is_failed {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_size(px(12.5))
                                .text_color(role_color)
                                .child(sub.role.clone()),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when_some(duration, |r, d| {
                            r.child(
                                detail_text(d)
                                    .font_family(theme::mono())
                                    .text_size(px(11.0))
                                    .text_color(if is_active {
                                        theme::ash()
                                    } else {
                                        theme::git_ignored()
                                    }),
                            )
                        })
                        .when(has_output, |r| {
                            r.child(icon_svg(
                                if is_expanded {
                                    "icons/chevron-down.svg"
                                } else {
                                    "icons/chevron-right.svg"
                                },
                                11.0,
                                theme::ash(),
                            ))
                        }),
                ),
        )
        .when(has_detail, |card| {
            card.child(
                div().w_full().min_w_0().pl(px(23.0)).child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(detail_color)
                        .child(sub.detail.clone()),
                ),
            )
        })
        .when(has_meta_row, |card| {
            let model_color = if is_active || is_failed {
                theme::bone()
            } else {
                theme::ash()
            };
            let reasoning_color = if is_active {
                theme::focus()
            } else {
                theme::git_ignored()
            };
            card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(23.0))
                    .pt(px(1.0))
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(5.0))
                    .when(has_model_chip, |row| {
                        let has_both = model_text.is_some() && reasoning_text.is_some();
                        row.child(
                            div()
                                .debug_selector(move || format!("{prefix}-subagent-meta-{meta_id}"))
                                .max_w_full()
                                .min_w_0()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(4.5))
                                .bg(theme::tint(theme::edge(), 0.34))
                                .border_1()
                                .border_color(theme::tint(theme::edge(), 0.55))
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .when_some(model_text.clone(), |chip, m| {
                                    chip.child(
                                        div()
                                            .min_w_0()
                                            .max_w(px(184.0))
                                            .truncate()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(model_color)
                                            .child(m),
                                    )
                                })
                                .when(has_both, |chip| {
                                    chip.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(10.0))
                                            .text_color(theme::git_ignored())
                                            .child("·"),
                                    )
                                })
                                .when_some(reasoning_text.clone(), |chip, r| {
                                    chip.child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(theme::mono())
                                            .text_size(px(10.0))
                                            .text_color(reasoning_color)
                                            .child(r),
                                    )
                                }),
                        )
                    })
                    .when_some(agent_type_text, |row, kind| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(100.0))
                                .truncate()
                                .px(px(5.5))
                                .py(px(1.5))
                                .rounded(px(4.5))
                                .bg(theme::tint(theme::floor(), 0.7))
                                .border_1()
                                .border_color(theme::tint(theme::edge(), 0.38))
                                .font_family(theme::mono())
                                .text_size(px(10.0))
                                .text_color(theme::git_ignored())
                                .child(kind),
                        )
                    }),
            )
        })
        .when(is_expanded, |card| {
            card.when_some(sub.output.clone(), |c, out| {
                c.child(
                    div()
                        .id(elem_id(format!(
                            "{prefix}-subagent-out-{}",
                            sub.created_seq
                        )))
                        .debug_selector(|| format!("{prefix}-subagent-out-{}", sub.created_seq))
                        .mt(px(3.0))
                        .ml(px(23.0))
                        .min_w_0()
                        .flex_shrink_0()
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .bg(theme::canvas())
                        .border_1()
                        .border_color(theme::tint(theme::edge(), 0.5))
                        .font_family(theme::mono())
                        .text_size(px(11.0))
                        .line_height(px(16.0))
                        .text_color(theme::ash())
                        .child(out),
                )
            })
        })
}

fn popover_frame(
    prefix: &'static str,
    suffix: &'static str,
    title: &'static str,
    header_meta: Option<(String, Rgba, Option<Rgba>)>,
    width: f32,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(elem_id(format!("{prefix}-{suffix}")))
        .w(px(width))
        .rounded(px(12.0))
        .bg(theme::panel_lift())
        .border_1()
        .border_color(theme::edge())
        .shadow_lg()
        .flex()
        .flex_col()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_shrink_0()
                .px(px(14.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(theme::tint(theme::edge(), 0.45))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(13.0))
                                .text_color(theme::bone())
                                .flex_shrink_0()
                                .child(title),
                        )
                        .when_some(header_meta, |row, (label, fg, dot)| {
                            row.child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .when_some(dot, |el, dot_color| {
                                        el.child(
                                            div()
                                                .size(px(6.0))
                                                .rounded_full()
                                                .bg(dot_color)
                                                .flex_shrink_0(),
                                        )
                                    })
                                    .child(detail_text(label).truncate().text_color(fg)),
                            )
                        }),
                )
                .child(
                    icon_button(
                        elem_id(format!("{prefix}-{suffix}-close")),
                        "icons/close.svg",
                        12.5,
                        22.0,
                        true,
                    )
                    .on_click(on_close),
                ),
        )
}
