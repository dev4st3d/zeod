//! Commit subject presentation shared by the history list and the commit header.

use std::ops::Range;

use gpui::{
    AnyElement, FontWeight, HighlightStyle, Rgba, SharedString, StyledText, div, prelude::*, px,
};

use crate::services::project_git::workflow;
use crate::theme::{self, terminal_manager as chrome};

#[derive(Clone)]
pub(super) struct CachedPrefix {
    kind: SharedString,
    scope: Option<SharedString>,
    breaking: bool,
    tone: Rgba,
}

#[derive(Clone)]
pub(super) enum CachedSubject {
    Plain(SharedString),
    Highlighted {
        text: SharedString,
        spans: Vec<Range<usize>>,
    },
}

fn prefix_tone(kind: &str, breaking: bool) -> Rgba {
    match kind {
        _ if breaking => theme::error(),
        "feat" => theme::success(),
        "fix" | "hotfix" => theme::modified(),
        "revert" => theme::error(),
        _ => theme::ash(),
    }
}

fn render_badge(
    kind: SharedString,
    scope: Option<SharedString>,
    breaking: bool,
    tone: Rgba,
) -> gpui::Div {
    div()
        .flex_shrink_0()
        .max_w(px(140.0))
        .h(px(18.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .overflow_hidden()
        .rounded(px(4.0))
        .bg(theme::tint(tone, 0.12))
        .font_family(chrome::CHROME_FONT)
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(tone)
        .child(div().flex_shrink_0().child(kind))
        .when_some(scope, |badge, scope| {
            badge.child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme::ash())
                    .child(scope),
            )
        })
        .when(breaking, |badge| {
            badge.child(div().flex_shrink_0().text_color(theme::error()).child("!"))
        })
}

fn render_highlighted(text: SharedString, spans: &[Range<usize>]) -> AnyElement {
    let code = HighlightStyle {
        background_color: Some(theme::tint(theme::bone(), 0.1).into()),
        ..Default::default()
    };
    StyledText::new(text)
        .with_highlights(spans.iter().cloned().map(|span| (span, code)))
        .into_any_element()
}

/// Precomputes Conventional Commits prefix and inline-code spans once per commit.
pub(super) fn prepare_subject(
    commit: &workflow::CommitSummary,
) -> (Option<CachedPrefix>, CachedSubject) {
    let prefix = commit.prefix();
    let cached_prefix = prefix.map(|p| {
        let kind = p.kind.to_ascii_lowercase();
        let tone = prefix_tone(&kind, p.breaking);
        CachedPrefix {
            kind: kind.into(),
            scope: p.scope.map(|s| SharedString::from(s.to_owned())),
            breaking: p.breaking,
            tone,
        }
    });
    let summary = prefix.map_or(commit.subject.as_str(), |p| p.summary);
    let cached_subject = match workflow::inline_code(summary) {
        Some((text, spans)) => CachedSubject::Highlighted {
            text: text.into(),
            spans,
        },
        None => CachedSubject::Plain(summary.to_owned().into()),
    };
    (cached_prefix, cached_subject)
}

pub(super) fn cached_prefix_badge(prefix: &CachedPrefix) -> gpui::Div {
    render_badge(
        prefix.kind.clone(),
        prefix.scope.clone(),
        prefix.breaking,
        prefix.tone,
    )
}

pub(super) fn cached_subject(subject: &CachedSubject) -> AnyElement {
    match subject {
        CachedSubject::Plain(text) => text.clone().into_any_element(),
        CachedSubject::Highlighted { text, spans } => render_highlighted(text.clone(), spans),
    }
}

/// Flat label for a Conventional Commits prefix. Tone only reinforces the text: the kind
/// is semibold and the scope is plain muted text, so both read without color.
pub(super) fn prefix_badge(prefix: workflow::CommitPrefix<'_>) -> gpui::Div {
    let kind = prefix.kind.to_ascii_lowercase();
    let tone = prefix_tone(&kind, prefix.breaking);
    render_badge(
        kind.into(),
        prefix.scope.map(|s| SharedString::from(s.to_owned())),
        prefix.breaking,
        tone,
    )
}

/// Subject text with `` `code` `` spans set on a soft fill instead of literal backticks.
pub(super) fn subject(text: &str) -> AnyElement {
    match workflow::inline_code(text) {
        Some((text, spans)) => render_highlighted(text.into(), &spans),
        None => text.to_owned().into_any_element(),
    }
}
