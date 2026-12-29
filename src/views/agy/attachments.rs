use std::sync::Arc;

use gpui::{
    Context, Div, Image, IntoElement, KeyDownEvent, MouseButton, ObjectFit, Stateful, Window, div,
    img, prelude::*, px,
};

use super::{AgyPane, ContextAttachment};
use crate::theme;
use crate::views::controls::{FocusVisible, detail_text, icon_button, icon_svg, text_tooltip};

impl AgyPane {
    pub(super) fn render_attachments(
        &self,
        attachments: &[ContextAttachment],
        turn_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let draft = turn_id.is_none();
        div()
            .id(("agy-attachments", turn_id.unwrap_or_default()))
            .w_full()
            .min_w_0()
            .max_h(px(128.0))
            .flex_shrink_0()
            .overflow_y_scroll()
            .flex()
            .flex_wrap()
            .items_end()
            .gap(px(8.0))
            .children(attachments.iter().enumerate().map(|(i, att)| {
                let label = att.label();
                match att {
                    ContextAttachment::Image { image, .. } => {
                        let image = image.clone();
                        let title = label.clone();
                        let thumb = div()
                            .id(("agy-attachment-content", i))
                            .debug_selector(|| {
                                format!("agy-thumbnail-{}-{i}", turn_id.unwrap_or_default())
                            })
                            .size(px(56.0))
                            .rounded(px(9.0))
                            .overflow_hidden()
                            .bg(theme::canvas())
                            .border_1()
                            .border_color(theme::tint(theme::edge(), 0.72))
                            .tab_index(0)
                            .cursor_pointer()
                            .tooltip(text_tooltip(format!("View {label}")))
                            .hover(|s| s.border_color(theme::focus()))
                            .focus_visible(|s| s.border_color(theme::focus()))
                            .child(
                                img(image.clone())
                                    .size_full()
                                    .object_fit(ObjectFit::Cover)
                                    .with_fallback(|| {
                                        div()
                                            .size_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_svg("icons/image.svg", 18.0, theme::ash()))
                                            .into_any_element()
                                    }),
                            )
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.s.composer_menu = None;
                                v.s.popover = None;
                                v.s.autocomplete = None;
                                v.image_preview = Some((title.clone(), image.clone()));
                                v.preview_focus.focus(w);
                                cx.notify();
                            }));

                        div()
                            .id(("agy-att", i))
                            .debug_selector(|| format!("agy-attachment-{i}"))
                            .relative()
                            .flex_shrink_0()
                            .when(draft, |wrap| wrap.pt(px(5.0)).pr(px(5.0)))
                            .child(thumb)
                            .when(draft, |wrap| {
                                wrap.child(
                                    div()
                                        .id(("agy-att-rm", i))
                                        .debug_selector(|| format!("agy-remove-{i}"))
                                        .absolute()
                                        .top_0()
                                        .right_0()
                                        .size(px(18.0))
                                        .rounded_full()
                                        .bg(theme::panel_lift())
                                        .border_1()
                                        .border_color(theme::edge())
                                        .shadow_sm()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .tab_index(0)
                                        .tooltip(text_tooltip("Remove image"))
                                        .hover(|s| {
                                            s.bg(theme::error_wash()).border_color(theme::error())
                                        })
                                        .focus_visible(|s| s.border_color(theme::focus()))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            if i < v.s.attachments.len() {
                                                v.s.attachments.remove(i);
                                                v.focus(w, cx);
                                                cx.notify();
                                            }
                                        }))
                                        .child(icon_svg("icons/close.svg", 9.5, theme::bone())),
                                )
                            })
                            .into_any_element()
                    }
                    ContextAttachment::File { display_name, .. } => div()
                        .id(("agy-att", i))
                        .debug_selector(|| format!("agy-attachment-{i}"))
                        .min_w_0()
                        .max_w_full()
                        .h(px(28.0))
                        .pl(px(8.0))
                        .pr(px(if draft { 3.0 } else { 8.0 }))
                        .rounded(px(7.0))
                        .bg(if draft {
                            theme::floor()
                        } else {
                            theme::canvas()
                        })
                        .border_1()
                        .border_color(theme::tint(theme::edge(), 0.7))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .tooltip(text_tooltip(label.clone()))
                        .child(icon_svg("icons/file-code.svg", 12.5, theme::ash()))
                        .child(
                            detail_text(display_name.clone())
                                .text_color(theme::bone())
                                .min_w_0()
                                .max_w(px(164.0))
                                .truncate(),
                        )
                        .when(draft, |chip| {
                            chip.child(
                                icon_button(("agy-att-rm", i), "icons/close.svg", 10.0, 20.0, true)
                                    .debug_selector(|| format!("agy-remove-{i}"))
                                    .tooltip(text_tooltip(format!("Remove {label}")))
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        if i < v.s.attachments.len() {
                                            v.s.attachments.remove(i);
                                            v.focus(w, cx);
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .into_any_element(),
                }
            }))
    }

    pub(super) fn render_image_preview(
        &self,
        label: &str,
        image: &Arc<Image>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id("agy-image-preview")
            .debug_selector(|| "agy-image-preview".into())
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme::scrim())
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .track_focus(&self.preview_focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if matches!(e.keystroke.key.as_str(), "escape" | "enter" | "space") {
                    v.close_image_preview(w, cx);
                }
                cx.stop_propagation();
            }))
            .on_click(cx.listener(|v, _, w, cx| v.close_image_preview(w, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .bg(theme::panel_lift())
                    .border_1()
                    .border_color(theme::edge())
                    .rounded(px(9.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        detail_text(label.to_owned())
                            .min_w_0()
                            .truncate()
                            .text_color(theme::bone()),
                    )
                    .child(
                        icon_button("agy-preview-close", "icons/close.svg", 13.0, 24.0, true)
                            .tooltip(text_tooltip("Close (Esc)"))
                            .on_click(cx.listener(|v, _, w, cx| v.close_image_preview(w, cx))),
                    ),
            )
            .child(
                img(image.clone())
                    .w_full()
                    .min_h_0()
                    .flex_1()
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(|| {
                        detail_text("Image preview unavailable")
                            .bg(theme::floor())
                            .into_any_element()
                    }),
            )
    }

    fn close_image_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.image_preview = None;
        self.focus(w, cx);
        cx.notify();
    }
}
