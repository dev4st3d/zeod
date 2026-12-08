//! Control behaviour and shared UI primitives across workbench views.

use std::cell::Cell;

use gpui::{
    AnyView, App, Context, DispatchPhase, Div, ElementId, FontWeight, InteractiveElement,
    IntoElement, MouseDownEvent, Refineable, Render, SharedString, Stateful, StyleRefinement,
    Styled, Task, Window, canvas, div, prelude::*, px, svg,
};
use gpui_component::menu::PopupMenuItem;

use crate::theme;
use crate::theme::terminal_manager as chrome;

thread_local! {
    // Per thread, so tests that each run their own app do not affect one another.
    static KEYBOARD_IN_USE: Cell<bool> = const { Cell::new(true) };
}

/// Whether the latest input was a key rather than a pointer press.
pub(crate) fn keyboard_in_use() -> bool {
    KEYBOARD_IN_USE.get()
}

fn set_keyboard_in_use(in_use: bool, window: &mut Window) {
    if KEYBOARD_IN_USE.replace(in_use) != in_use {
        window.refresh();
    }
}

/// Notes every key press, including those that trigger a bound action.
pub(crate) fn watch_keyboard(cx: &mut App) {
    cx.intercept_keystrokes(|_, window, _| set_keyboard_in_use(true, window))
        .detach();
}

/// Notes pointer presses anywhere in the window. Add it once, to the window root.
pub(crate) fn watch_pointer() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|_: &MouseDownEvent, phase, window, _| {
                if phase == DispatchPhase::Capture {
                    set_keyboard_in_use(false, window);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

pub(crate) trait FocusVisible: InteractiveElement + Styled + Sized {
    /// Like `focus`, but shown only while the keyboard is in use, so a clicked
    /// control does not stay lit.
    ///
    /// GPUI 0.2.2 also replaces an element's whole text style when a state style
    /// sets any text property. The element's own typography is carried over, so
    /// set it before calling this.
    fn focus_visible(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        if !keyboard_in_use() {
            return self;
        }
        let mut state = f(StyleRefinement::default());
        if let Some(change) = state.text.take() {
            let mut text = self.text_style().clone().unwrap_or_default();
            text.refine(&change);
            state.text = Some(text);
        }
        self.focus(|_| state)
    }
}

impl<E: InteractiveElement + Styled> FocusVisible for E {}

/// A one-line label that brightens while `group` is hovered.
///
/// GPUI 0.2.2 colors text during layout, before it knows what is hovered, so a
/// hover text color never reaches a label. Visibility is applied at paint time,
/// so this swaps between a resting copy and a bright one.
pub(crate) fn hover_label(group: impl Into<SharedString>, label: impl IntoElement + Clone) -> Div {
    let group = group.into();
    // Both copies share one grid cell, so they are measured and clipped alike.
    let copy = || div().col_start(1).row_start(1).min_w_0();
    div()
        .grid()
        .grid_cols(1)
        .min_w_0()
        .whitespace_nowrap()
        .child(
            copy()
                .group_hover(group.clone(), |style| style.invisible())
                .child(label.clone()),
        )
        .child(
            copy()
                .invisible()
                .text_color(theme::bone())
                .group_hover(group, |style| style.visible())
                .child(label),
        )
}

/// 2px vertical accent bar marking a focused list cursor.
pub(crate) fn focus_bar() -> Div {
    div()
        .absolute()
        .left_0()
        .top(px(4.0))
        .bottom(px(4.0))
        .w(px(2.0))
        .rounded(px(1.0))
        .bg(theme::focus())
}

/// Selected-option checkmark shared by menus and pickers.
pub(crate) fn check_mark() -> impl IntoElement {
    svg()
        .path("icons/check.svg")
        .size(px(14.0))
        .flex_shrink_0()
        .text_color(theme::focus())
}

/// Standard secondary bordered button with proper disabled dimming and focus ring.
pub(crate) fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .h(px(chrome::CONTROL_HEIGHT))
        .px(px(chrome::CONTROL_INSET))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(chrome::SMALL_GAP))
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(theme::edge())
        .font_family(chrome::CHROME_FONT)
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(chrome::CONTROL_TEXT_SIZE))
        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
        .whitespace_nowrap()
        .text_color(theme::bone())
        .when(!enabled, |button| button.opacity(0.45))
        .when(enabled, |button| {
            button
                .tab_index(0)
                .cursor_pointer()
                .hover(|style| style.bg(theme::panel_hover()))
                .active(|style| style.bg(theme::selection()))
                .focus_visible(|style| style.border_color(theme::focus()).bg(theme::panel_lift()))
        })
        .child(label)
}

/// GPUI 0.2.2 hard-codes a 500 ms tooltip delay. The view stays empty for
/// `TOOLTIP_EXTRA_DELAY` longer so labels appear only on a deliberate hover;
/// leaving the target drops the view and cancels the reveal.
struct WorkbenchTooltip {
    label: SharedString,
    visible: bool,
    _reveal: Task<()>,
}

impl Render for WorkbenchTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div();
        }
        div()
            .max_w(px(chrome::TOOLTIP_MAX_WIDTH))
            .px(px(chrome::INSET))
            .py(px(chrome::COMPACT_GAP))
            .rounded(px(chrome::CONTROL_RADIUS))
            .font_weight(FontWeight::NORMAL)
            .bg(theme::panel_lift())
            .border_1()
            .border_color(theme::edge_hard())
            .font_family(chrome::CHROME_FONT)
            .text_size(px(chrome::CHROME_TEXT_SIZE))
            .line_height(px(chrome::CHROME_LINE_HEIGHT))
            .text_color(theme::bone())
            .whitespace_normal()
            .child(self.label.clone())
    }
}

pub(crate) fn text_tooltip(
    label: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_, cx| {
        cx.new(|cx: &mut Context<WorkbenchTooltip>| WorkbenchTooltip {
            label: label.clone(),
            visible: false,
            _reveal: cx.spawn(async move |tooltip, cx| {
                cx.background_executor()
                    .timer(chrome::TOOLTIP_EXTRA_DELAY)
                    .await;
                let _ = tooltip.update(cx, |tooltip: &mut WorkbenchTooltip, cx| {
                    tooltip.visible = true;
                    cx.notify();
                });
            }),
        })
        .into()
    }
}

/// Popup menu row sized like the app's dropdowns, with an optional muted shortcut.
pub(crate) fn menu_item(
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, _| {
        let debug_label = label.clone();
        div()
            .debug_selector(move || format!("menu-{debug_label}"))
            .flex_1()
            .min_w_0()
            .h(px(chrome::OPTION_ROW_HEIGHT))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(24.0))
            .font_weight(FontWeight::NORMAL)
            .text_size(px(chrome::CONTROL_TEXT_SIZE))
            .line_height(px(chrome::CONTROL_LINE_HEIGHT))
            .child(label.clone())
            .when_some(shortcut, |row, shortcut| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(chrome::DETAIL_TEXT_SIZE))
                        .text_color(theme::ash())
                        .child(shortcut),
                )
            })
    })
}
