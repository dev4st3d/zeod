//! Read-only raster image tabs for files the text editor cannot open.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    ClickEvent, Context, EventEmitter, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    ObjectFit, Render, RenderImage, SharedString, Task, Window, div, img, prelude::*, px,
};

use super::controls::{
    action_button, icon_button, lazy_tooltip, pane_placeholder, segmented_option, text_tooltip,
};
use crate::services::project_files::{self, FileError, ImageKind};
use crate::theme::{self, terminal_manager as chrome};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageViewerEvent {
    Changed,
}

struct LoadedImage {
    format: ImageKind,
    dims: Option<(u32, u32)>,
    byte_len: usize,
    image: Arc<RenderImage>,
}

pub(crate) struct ImageViewer {
    project: PathBuf,
    path: PathBuf,
    focus: FocusHandle,
    loaded: Option<LoadedImage>,
    fit: bool,
    loading: bool,
    error: Option<FileError>,
    generation: u64,
    _load_task: Option<Task<()>>,
}

impl ImageViewer {
    pub(crate) fn open(
        project: PathBuf,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|v: &mut Self, cx| {
            if let Some(loaded) = v.loaded.take() {
                cx.drop_image(loaded.image, None);
            }
        })
        .detach();
        let mut viewer = Self {
            project,
            path,
            focus: cx.focus_handle().tab_stop(true),
            loaded: None,
            fit: true,
            loading: false,
            error: None,
            generation: 0,
            _load_task: None,
        };
        viewer.load(window, cx);
        viewer
    }

    pub(crate) fn title(&self) -> String {
        self.path
            .file_name()
            .map_or_else(|| "Image".into(), |n| n.to_string_lossy().into_owned())
    }

    pub(crate) fn focus(&self, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.focus);
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.loading
    }

    pub(crate) fn retarget(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.path = path;
        cx.notify();
    }

    pub(crate) fn reload_clean(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(window, cx);
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (project, path, svg_renderer) =
            (self.project.clone(), self.path.clone(), cx.svg_renderer());
        self.generation = self.generation.wrapping_add(1);
        let gen_id = self.generation;
        self.loading = true;
        self.error = None;
        let work = cx.background_executor().spawn(async move {
            let snap = project_files::load_image_file(&project, &path)?;
            let byte_len = snap.bytes.len();
            let fmt = match snap.format {
                ImageKind::Png => gpui::ImageFormat::Png,
                ImageKind::Jpeg => gpui::ImageFormat::Jpeg,
                ImageKind::Gif => gpui::ImageFormat::Gif,
                ImageKind::Webp => gpui::ImageFormat::Webp,
                ImageKind::Bmp => gpui::ImageFormat::Bmp,
                ImageKind::Tiff => gpui::ImageFormat::Tiff,
            };
            let image = gpui::Image::from_bytes(fmt, snap.bytes)
                .to_image_data(svg_renderer)
                .map_err(|_| FileError::NotImage)?;
            Ok::<_, FileError>(LoadedImage {
                format: snap.format,
                dims: snap.width.zip(snap.height),
                byte_len,
                image,
            })
        });
        let handle = window.window_handle();
        self._load_task = Some(cx.spawn(async move |viewer, cx| {
            let result = work.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = viewer.update(cx, |v, cx| {
                    if v.generation != gen_id {
                        if let Ok(stale) = result {
                            cx.drop_image(stale.image, Some(window));
                        }
                        return;
                    }
                    v.loading = false;
                    match result {
                        Ok(loaded) => {
                            if let Some(prev) = v.loaded.replace(loaded) {
                                cx.drop_image(prev.image, Some(window));
                            }
                            v.error = None;
                        }
                        Err(err) => v.error = Some(err),
                    }
                    cx.emit(ImageViewerEvent::Changed);
                    cx.notify();
                });
            });
        }));
        cx.emit(ImageViewerEvent::Changed);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        if !self.focus.is_focused(window) || m.control || m.alt || m.platform {
            return;
        }
        match event.keystroke.key.as_str() {
            "0" if self.loaded.is_some() => self.fit = true,
            "1" if self.loaded.is_some() => self.fit = false,
            "r" | "f5" => {
                self.load(window, cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn status(&self) -> String {
        if self.loading {
            return if self.loaded.is_none() {
                "Opening image…"
            } else {
                "Reloading image…"
            }
            .into();
        }
        let Some(l) = &self.loaded else {
            return "Image unavailable".into();
        };
        let sz = match l.byte_len {
            b if b < 1024 => format!("{b} B"),
            b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
            b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
        };
        match l.dims {
            Some((w, h)) => format!("{} · {w} × {h} · {sz}", l.format.label()),
            None => format!("{} · {sz}", l.format.label()),
        }
    }
}

impl EventEmitter<ImageViewerEvent> for ImageViewer {}

impl Render for ImageViewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (ready, fit, status) = (self.loaded.is_some(), self.fit, self.status());
        let relative = self
            .path
            .strip_prefix(&self.project)
            .unwrap_or(&self.path)
            .to_path_buf();
        let tip_status = status.clone();
        let mode_btn = |id: &'static str, label: &'static str, target: bool, tip: &'static str| {
            segmented_option(id, label, fit == target)
                .h(px(20.0))
                .tooltip(text_tooltip(tip))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.fit = target;
                    cx.notify();
                }))
        };
        let stage = if let Some(loaded) = &self.loaded {
            let image = img(loaded.image.clone())
                .id("open-image")
                .object_fit(if fit {
                    ObjectFit::Contain
                } else {
                    ObjectFit::None
                });
            let content = if fit {
                image.size_full().into_any_element()
            } else {
                div()
                    .id("image-actual")
                    .size_full()
                    .overflow_scroll()
                    .child(image)
                    .into_any_element()
            };
            div()
                .id("image-stage")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|v, ev: &ClickEvent, window, cx| {
                    window.focus(&v.focus);
                    if ev.click_count() == 2 {
                        v.fit = !v.fit;
                        cx.notify();
                    }
                }))
                .child(content)
                .into_any_element()
        } else {
            pane_placeholder(if self.loading {
                "Opening image…"
            } else {
                "This image could not be opened."
            })
            .into_any_element()
        };

        div()
            .id("image-viewer")
            .key_context("ImageViewer")
            .track_focus(&self.focus)
            .tab_index(0)
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme::canvas())
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .id("image-header")
                    .debug_selector(|| "image-header".into())
                    .h(px(36.0))
                    .flex_shrink_0()
                    .pl(px(12.0))
                    .pr(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .border_b_1()
                    .border_color(theme::edge())
                    .font_family(chrome::CHROME_FONT)
                    .text_color(theme::bone())
                    .child(
                        img(crate::assets::project_icon(&self.path, false, false))
                            .size(px(16.0))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .id("image-file-meta")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap(px(8.0))
                            .overflow_hidden()
                            .tooltip(lazy_tooltip(move || {
                                SharedString::from(format!("{} · {tip_status}", relative.display()))
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(self.title()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme::mono())
                                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                    .text_color(theme::ash())
                                    .child(status),
                            ),
                    )
                    .when(ready, |bar| {
                        bar.child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(2.0))
                                .p(px(2.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(theme::edge())
                                .child(mode_btn("fit-image", "Fit", true, "Fit image to pane"))
                                .child(mode_btn(
                                    "actual-image",
                                    "100%",
                                    false,
                                    "Show image at 100%",
                                )),
                        )
                    })
                    .child(
                        icon_button("reload-image", "icons/refresh.svg", 14.0, 26.0, true)
                            .tooltip(text_tooltip("Reload image"))
                            .on_click(cx.listener(|v, _, window, cx| v.load(window, cx))),
                    ),
            )
            .child(stage)
            .when_some(self.error.as_ref(), |view, error| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .px(px(chrome::CONTENT_INSET))
                        .py(px(chrome::INSET))
                        .flex()
                        .items_center()
                        .gap(px(chrome::GAP))
                        .bg(theme::error_wash())
                        .font_family(chrome::CHROME_FONT)
                        .text_size(px(chrome::CONTROL_TEXT_SIZE))
                        .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                        .text_color(theme::error())
                        .child(div().flex_1().min_w_0().child(error.to_string()))
                        .child(
                            action_button("retry-image", "Retry", true)
                                .on_click(cx.listener(|v, _, window, cx| v.load(window, cx))),
                        )
                        .when(ready, |bar| {
                            bar.child(
                                action_button("dismiss-image-error", "Dismiss", true).on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.error = None;
                                        cx.notify();
                                    }),
                                ),
                            )
                        }),
                )
            })
    }
}
