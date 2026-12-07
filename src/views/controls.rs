//! Control behaviour shared across views, mostly covering GPUI 0.2.2 gaps.

use std::cell::Cell;

use gpui::{
    App, DispatchPhase, Div, FontWeight, InteractiveElement, IntoElement, MouseDownEvent,
    Refineable, SharedString, StyleRefinement, Styled, Window, canvas, div, prelude::*, px,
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

/// Popup menu row sized like the app's dropdowns, with an optional muted shortcut.
pub(crate) fn menu_item(
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, _| {
        let selector = format!("menu-{label}");
        div()
            .debug_selector(move || selector.clone())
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, FocusHandle, Hsla, Modifiers, MouseButton, Render, RenderOnce, TestAppContext,
        VisualTestContext, point, rgb,
    };
    use std::{cell::RefCell, rc::Rc};

    type Painted = Rc<RefCell<Vec<Hsla>>>;

    /// Records the text color of whichever copy of it actually paints.
    #[derive(Clone, IntoElement)]
    struct Probe(Painted);

    impl RenderOnce for Probe {
        fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
            canvas(
                |_, _, _| {},
                move |_, _, window, _| self.0.borrow_mut().push(window.text_style().color),
            )
        }
    }

    struct Host {
        focus: FocusHandle,
        label: Painted,
        control: Painted,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_start()
                .child(watch_pointer())
                .child(
                    div()
                        .id("hovered")
                        .group("hovered")
                        .w(px(100.0))
                        .h(px(20.0))
                        .text_color(rgb(0xff0000))
                        .child(hover_label("hovered", Probe(self.label.clone()))),
                )
                .child(
                    div()
                        .id("control")
                        .debug_selector(|| "control".into())
                        .track_focus(&self.focus)
                        .flex()
                        .text_size(px(10.0))
                        .text_color(rgb(0xff0000))
                        .focus_visible(|style| style.text_color(rgb(0x00ff00)))
                        .child("label")
                        .child(Probe(self.control.clone())),
                )
        }
    }

    fn host(cx: &mut TestAppContext) -> (gpui::Entity<Host>, &mut VisualTestContext) {
        KEYBOARD_IN_USE.set(true);
        cx.update(watch_keyboard);
        cx.add_window_view(|_, cx| Host {
            focus: cx.focus_handle(),
            label: Painted::default(),
            control: Painted::default(),
        })
    }

    fn repaint(cx: &mut VisualTestContext, painted: &Painted) -> Vec<Hsla> {
        painted.borrow_mut().clear();
        // A window update draws at once; `cx.refresh` only queues the redraw.
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let mut colors = painted.borrow().clone();
        colors.dedup();
        colors
    }

    #[gpui::test]
    fn hovering_brightens_a_label(cx: &mut TestAppContext) {
        let (view, cx) = host(cx);
        let painted = view.read_with(cx, |view, _| view.label.clone());
        // The test pointer starts at the origin, which is over the label.
        cx.simulate_mouse_move(point(px(300.0), px(300.0)), None, Modifiers::none());
        assert_eq!(repaint(cx, &painted), [Hsla::from(rgb(0xff0000))]);

        cx.simulate_mouse_move(point(px(5.0), px(5.0)), None, Modifiers::none());
        assert_eq!(repaint(cx, &painted), [Hsla::from(theme::bone())]);
    }

    #[gpui::test]
    fn focus_style_keeps_typography_and_follows_the_keyboard(cx: &mut TestAppContext) {
        let (view, cx) = host(cx);
        let (focus, painted) =
            view.read_with(cx, |view, _| (view.focus.clone(), view.control.clone()));
        repaint(cx, &painted);
        let resting = cx.debug_bounds("control").unwrap();

        cx.update(|window, _| window.focus(&focus));
        assert_eq!(repaint(cx, &painted), [Hsla::from(rgb(0x00ff00))]);
        // Test text width follows font size, so a lost text style would show here.
        assert_eq!(cx.debug_bounds("control").unwrap(), resting);

        cx.simulate_mouse_down(resting.center(), MouseButton::Left, Modifiers::none());
        assert_eq!(repaint(cx, &painted), [Hsla::from(rgb(0xff0000))]);
        assert!(cx.update(|window, _| focus.is_focused(window)));

        cx.simulate_keystrokes("a");
        assert_eq!(repaint(cx, &painted), [Hsla::from(rgb(0x00ff00))]);
    }
}
