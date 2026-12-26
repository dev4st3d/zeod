//! Control behaviour and shared UI primitives across workbench views.

use std::cell::Cell;

use gpui::{
    AnyView, App, ClickEvent, Context, DispatchPhase, Div, ElementId, Entity, FontWeight,
    InteractiveElement, IntoElement, MouseDownEvent, Refineable, Render, Rgba, SharedString,
    Stateful, StatefulInteractiveElement, StyleRefinement, Styled, Svg, Task, Window, canvas, div,
    prelude::*, px, svg,
};
use gpui_component::menu::PopupMenuItem;

use crate::theme;
use crate::theme::terminal_manager as chrome;

thread_local! {
    static KEYBOARD_IN_USE: Cell<bool> = const { Cell::new(true) };
}

pub(crate) fn keyboard_in_use() -> bool {
    KEYBOARD_IN_USE.get()
}

fn set_keyboard_in_use(in_use: bool, window: &mut Window) {
    if KEYBOARD_IN_USE.replace(in_use) != in_use {
        window.refresh();
    }
}

pub(crate) fn watch_keyboard(cx: &mut App) {
    cx.intercept_keystrokes(|_, window, _| set_keyboard_in_use(true, window))
        .detach();
}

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
    /// Like `focus`, shown only while the keyboard is in use. Preserves the
    /// element's text style against GPUI 0.2.2's whole-style replacement.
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

pub(crate) trait OnClickIf: StatefulInteractiveElement + Sized {
    fn on_click_if(
        self,
        enabled: bool,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        if enabled {
            self.on_click(listener)
        } else {
            self
        }
    }
}

impl<E: StatefulInteractiveElement> OnClickIf for E {}

/// A one-line label that brightens while `group` is hovered.
/// Swaps visibility at paint time because GPUI 0.2.2 resolves text color at layout time.
pub(crate) fn hover_label(group: impl Into<SharedString>, label: impl IntoElement + Clone) -> Div {
    let group = group.into();
    let copy = || div().col_start(1).row_start(1).min_w_0();
    div()
        .grid()
        .grid_cols(1)
        .min_w_0()
        .whitespace_nowrap()
        .child(
            copy()
                .group_hover(group.clone(), |s| s.invisible())
                .child(label.clone()),
        )
        .child(
            copy()
                .invisible()
                .text_color(theme::bone())
                .group_hover(group, |s| s.visible())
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

#[inline]
pub(crate) fn icon_svg(path: impl Into<SharedString>, size: f32, color: Rgba) -> Svg {
    svg()
        .path(path.into())
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

pub(crate) fn check_mark() -> Svg {
    icon_svg("icons/check.svg", 14.0, theme::focus())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonVariant {
    Secondary,
    Primary,
    Quiet,
    Danger,
}

/// Shared workbench button across Secondary, Primary, Quiet, and Danger variants.
pub(crate) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    height: f32,
    px_pad: f32,
    enabled: bool,
) -> Stateful<Div> {
    let label = label.into();
    let base = div()
        .id(id)
        .h(px(height))
        .px(px(px_pad))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(chrome::SMALL_GAP))
        .rounded(px(chrome::CONTROL_RADIUS))
        .font_family(chrome::CHROME_FONT)
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(chrome::CONTROL_TEXT_SIZE))
        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
        .whitespace_nowrap()
        .when(!enabled, |b| b.opacity(0.45));
    let styled = match variant {
        ButtonVariant::Secondary => base
            .border_1()
            .border_color(theme::edge())
            .text_color(theme::bone())
            .when(enabled, |b| {
                b.tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::panel_hover()))
                    .active(|s| s.bg(theme::selection()))
                    .focus_visible(|s| s.border_color(theme::focus()).bg(theme::panel_lift()))
            }),
        ButtonVariant::Primary => base
            .border_1()
            .border_color(theme::focus())
            .bg(theme::focus())
            .text_color(theme::on_accent())
            .when(enabled, |b| {
                b.tab_index(0)
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(theme::accent_hover())
                            .border_color(theme::accent_hover())
                    })
                    .active(|s| {
                        s.bg(theme::accent_pressed())
                            .border_color(theme::accent_pressed())
                    })
                    .focus_visible(|s| s.border_color(theme::bone()))
            }),
        ButtonVariant::Quiet => base
            .border_1()
            .border_color(gpui::transparent_black())
            .text_color(theme::ash())
            .when(enabled, |b| {
                b.tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::panel_hover()).text_color(theme::bone()))
                    .active(|s| s.bg(theme::selection()).text_color(theme::bone()))
                    .focus_visible(|s| s.border_color(theme::focus()).bg(theme::panel_lift()))
            }),
        ButtonVariant::Danger => base
            .border_1()
            .border_color(theme::error())
            .bg(theme::error_wash())
            .text_color(theme::error())
            .when(enabled, |b| {
                b.tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::panel_hover()))
                    .active(|s| s.bg(theme::selection()))
                    .focus_visible(|s| s.border_color(theme::focus()))
            }),
    };
    styled.child(label)
}

/// Standard 32px secondary bordered button.
pub(crate) fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    button(
        id,
        label,
        ButtonVariant::Secondary,
        chrome::CONTROL_HEIGHT,
        chrome::CONTROL_INSET,
        enabled,
    )
}

/// Square ghost icon button with consistent focus/hover/active/disabled states.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    icon_size: f32,
    box_size: f32,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(box_size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(chrome::CONTROL_RADIUS))
        .border_1()
        .border_color(gpui::transparent_black())
        .when(!enabled, |b| b.opacity(0.45))
        .when(enabled, |b| {
            b.tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(theme::panel_hover()))
                .active(|s| s.bg(theme::selection()))
                .focus_visible(|s| s.border_color(theme::focus()).bg(theme::panel_lift()))
        })
        .child(icon_svg(
            icon,
            icon_size,
            if enabled {
                theme::ash()
            } else {
                theme::git_ignored()
            },
        ))
}

/// Compact muted detail line (11px / 16px, ash).
pub(crate) fn detail_text(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .text_color(theme::ash())
        .child(text.into())
}

/// Centered empty/loading pane placeholder.
pub(crate) fn pane_placeholder(message: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(chrome::CONTENT_INSET))
        .text_size(px(chrome::CHROME_TEXT_SIZE))
        .line_height(px(chrome::CHROME_LINE_HEIGHT))
        .text_color(theme::ash())
        .child(message.into())
}

/// Floating popup menu container.
pub(crate) fn popup_shell(width: f32) -> Div {
    div()
        .w(px(width))
        .p(px(chrome::MENU_INSET))
        .rounded(px(chrome::CONTROL_RADIUS))
        .bg(theme::panel_lift())
        .border_1()
        .border_color(theme::edge())
        .flex()
        .flex_col()
        .gap(px(2.0))
}

/// Keyboard cursor stepping shared by listboxes and panels (`up`/`down`/`home`/`end`).
pub(crate) fn step_list(current: Option<usize>, len: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match key {
        "down" => current.map_or(0, |i| (i + 1).min(len - 1)),
        "up" => current.map_or(len - 1, |i| i.saturating_sub(1)),
        "home" => 0,
        "end" => len - 1,
        _ => return None,
    })
}

/// Segmented control option (e.g. Split/Unified, Fit/100%).
pub(crate) fn segmented_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.0))
        .px(px(chrome::COMPACT_GAP))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(chrome::CONTROL_RADIUS - 1.0))
        .cursor_pointer()
        .tab_index(0)
        .text_size(px(chrome::DETAIL_TEXT_SIZE))
        .line_height(px(chrome::DETAIL_LINE_HEIGHT))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active { theme::bone() } else { theme::ash() })
        .when(active, |el| el.bg(theme::selection()))
        .when(!active, |el| el.hover(|s| s.bg(theme::panel_hover())))
        .focus_visible(|s| s.border_1().border_color(theme::focus()))
        .child(label.into())
}

/// Delayed tooltip view; waits `TOOLTIP_EXTRA_DELAY` beyond GPUI's 500 ms default.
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

fn spawn_tooltip(label: SharedString, cx: &mut App) -> AnyView {
    cx.new(|cx: &mut Context<WorkbenchTooltip>| WorkbenchTooltip {
        label,
        visible: false,
        _reveal: cx.spawn(async move |tooltip, cx| {
            cx.background_executor()
                .timer(chrome::TOOLTIP_EXTRA_DELAY)
                .await;
            let _ = tooltip.update(cx, |t: &mut WorkbenchTooltip, cx| {
                t.visible = true;
                cx.notify();
            });
        }),
    })
    .into()
}

pub(crate) fn text_tooltip(
    label: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_, cx| spawn_tooltip(label.clone(), cx)
}

/// Tooltip that formats its text only when actually hovered, avoiding per-frame allocations.
pub(crate) fn lazy_tooltip(
    make: impl Fn() -> SharedString + 'static,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| spawn_tooltip(make(), cx)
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
                row.child(detail_text(shortcut).flex_shrink_0())
            })
    })
}

/// Popup menu item that dispatches a deferred entity update on click.
pub(crate) fn deferred_menu_item<V: 'static>(
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
    owner: &Entity<V>,
    action: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> PopupMenuItem {
    let owner = owner.clone();
    let action = std::rc::Rc::new(action);
    menu_item(label, shortcut).on_click(move |_, window, cx| {
        let owner = owner.clone();
        let action = action.clone();
        window.defer(cx, move |window, cx| {
            owner.update(cx, |view, cx| action(view, window, cx));
        });
    })
}
