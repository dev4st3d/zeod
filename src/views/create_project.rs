//! Modal dialog for creating a new empty project folder inside the configured root directory.

use std::path::PathBuf;

use gpui::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, FontWeight, IntoElement, KeyBinding,
    KeyDownEvent, MouseButton, Render, SharedString, Subscription, Task, Window, actions, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

use super::controls::{
    ButtonVariant, OnClickIf, action_button, button, detail_text, icon_button, icon_svg,
    text_tooltip,
};
use crate::services::project_root::{self, CreateProjectError};
use crate::theme::{self, terminal_manager as chrome};

actions!(create_project, [FocusNextControl, FocusPrevControl]);

const DIALOG_CONTEXT: &str = "CreateProjectDialog";
const DIALOG_WIDTH: f32 = 460.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateProjectEvent {
    Created(PathBuf),
    OpenSettings,
    Closed,
}

pub(crate) struct CreateProjectDialog {
    root: PathBuf,
    root_prefix: String,
    root_display: SharedString,
    name_input: Entity<InputState>,
    name_text: String,
    creating: bool,
    error: Option<CreateProjectError>,
    focus: FocusHandle,
    first_stop: FocusHandle,
    cancel_stop: FocusHandle,
    create_stop: FocusHandle,
    _input_sub: Subscription,
    _root_check: Task<()>,
}

impl EventEmitter<CreateProjectEvent> for CreateProjectDialog {}

impl CreateProjectDialog {
    pub(crate) fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root_prefix = project_root::root_prefix_display(&root);
        let root_display: SharedString = root.to_string_lossy().into_owned().into();
        let name_input = cx.new(|cx| {
            let input = InputState::new(window, cx).placeholder("e.g. my-app");
            input.focus(window, cx);
            input
        });
        let input_sub = cx.subscribe_in(
            &name_input,
            window,
            |dialog, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    dialog.name_text = input.read(cx).value().to_string();
                    if !dialog
                        .error
                        .as_ref()
                        .is_some_and(CreateProjectError::is_root_unavailable)
                    {
                        dialog.error = None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => dialog.submit(window, cx),
                _ => {}
            },
        );
        let check_dir = root.clone();
        let check = cx
            .background_executor()
            .spawn(async move { check_dir.is_dir() });
        let root_check = cx.spawn(async move |dialog, cx| {
            let exists = check.await;
            if !exists {
                let _ = dialog.update(cx, |d, cx| {
                    if d.error.is_none() {
                        d.error = Some(CreateProjectError::RootUnavailable(
                            "The default projects folder could not be found. Choose another folder in Settings."
                                .into(),
                        ));
                        cx.notify();
                    }
                });
            }
        });
        Self {
            root,
            root_prefix,
            root_display,
            name_input,
            name_text: String::new(),
            creating: false,
            error: None,
            focus: cx.focus_handle(),
            first_stop: cx.focus_handle().tab_stop(true),
            cancel_stop: cx.focus_handle().tab_stop(true),
            create_stop: cx.focus_handle().tab_stop(true),
            _input_sub: input_sub,
            _root_check: root_check,
        }
    }

    /// Deeper context outranks Root's Tab bindings so focus stays inside the dialog.
    pub(crate) fn bind_keys(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("tab", FocusNextControl, Some(DIALOG_CONTEXT)),
            KeyBinding::new("shift-tab", FocusPrevControl, Some(DIALOG_CONTEXT)),
        ]);
    }

    pub(crate) fn is_creating(&self) -> bool {
        self.creating
    }

    fn can_submit(&self) -> bool {
        !self.creating && !self.name_text.trim().is_empty()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        let raw_name = self.name_input.read(cx).value().to_string();
        self.name_text = raw_name.clone();
        if let Err(msg) = project_root::validate_project_name(&raw_name) {
            self.error = Some(CreateProjectError::InvalidName(msg));
            self.name_input.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
            return;
        }
        self.creating = true;
        self.error = None;
        let root = self.root.clone();
        let work = cx
            .background_executor()
            .spawn(async move { project_root::create_project_folder(&root, &raw_name) });
        cx.spawn_in(window, async move |dialog, cx| {
            let result = work.await;
            let _ = cx.update(|w, cx| {
                let _ = dialog.update(cx, |d, cx| {
                    d.creating = false;
                    match result {
                        Ok(created) => cx.emit(CreateProjectEvent::Created(created)),
                        Err(err) => {
                            d.error = Some(err);
                            d.name_input.update(cx, |i, cx| i.focus(w, cx));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn step_dialog_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if forward {
            window.focus_next();
        } else {
            window.focus_prev();
        }
        if !self.focus.contains_focused(window, cx) {
            let target = if forward {
                &self.first_stop
            } else if self.can_submit() {
                &self.create_stop
            } else {
                &self.cancel_stop
            };
            window.focus(target);
        }
    }

    fn on_dialog_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" if !self.creating => cx.emit(CreateProjectEvent::Closed),
            "f6" if event.keystroke.modifiers.shift => self.step_dialog_focus(false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_close = !self.creating;
        div()
            .h(px(chrome::TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .pl(px(chrome::TOOLBAR_INSET))
            .pr(px(chrome::COMPACT_GAP))
            .border_b_1()
            .border_color(theme::edge())
            .child(
                div()
                    .font_family(chrome::HEADING_FONT)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(chrome::CHECKLIST_HEADING_SIZE))
                    .text_color(theme::bone())
                    .child("Create project"),
            )
            .child(
                icon_button(
                    "create-project-close",
                    "icons/close.svg",
                    chrome::ICON_SIZE,
                    chrome::CONTROL_HEIGHT,
                    can_close,
                )
                .track_focus(&self.first_stop.clone().tab_stop(can_close))
                .tooltip(text_tooltip("Cancel · Esc"))
                .on_click_if(
                    can_close,
                    cx.listener(|_, _, _, cx| cx.emit(CreateProjectEvent::Closed)),
                ),
            )
    }

    fn body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let trimmed = self.name_text.trim();
        let root_err = self
            .error
            .as_ref()
            .is_some_and(CreateProjectError::is_root_unavailable);
        let name_err = self.error.is_some() && !root_err;
        let full_path_tip: SharedString = if trimmed.is_empty() {
            self.root_display.clone()
        } else {
            self.root
                .join(trimmed)
                .to_string_lossy()
                .into_owned()
                .into()
        };
        let can_change = !self.creating;
        div()
            .px(px(chrome::CONTENT_INSET))
            .py(px(chrome::INSET + chrome::SMALL_GAP))
            .flex()
            .flex_col()
            .gap(px(chrome::GAP + 2.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(chrome::SMALL_GAP))
                    .child(section_label("Project name"))
                    .child(
                        div()
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .bg(if name_err {
                                theme::error_wash()
                            } else {
                                theme::canvas()
                            })
                            .child(
                                Input::new(&self.name_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .px(px(chrome::COMPACT_GAP))
                                    .py_0()
                                    .h(px(chrome::CONTROL_HEIGHT))
                                    .font_family(chrome::CHROME_FONT)
                                    .font_weight(FontWeight::NORMAL)
                                    .text_size(px(chrome::CONTROL_TEXT_SIZE))
                                    .disabled(self.creating),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(chrome::SMALL_GAP))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(chrome::COMPACT_GAP))
                            .child(section_label("Location"))
                            .child(
                                button(
                                    "create-project-change-root",
                                    "Change…",
                                    ButtonVariant::Quiet,
                                    22.0,
                                    chrome::SMALL_GAP,
                                    can_change,
                                )
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .tooltip(text_tooltip("Change default projects folder in Settings"))
                                .on_click_if(
                                    can_change,
                                    cx.listener(|_, _, _, cx| {
                                        cx.emit(CreateProjectEvent::OpenSettings)
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .id("create-project-path-preview")
                            .px(px(chrome::COMPACT_GAP))
                            .py(px(7.0))
                            .flex()
                            .items_center()
                            .gap(px(chrome::COMPACT_GAP))
                            .min_w_0()
                            .rounded(px(chrome::CONTROL_RADIUS))
                            .bg(if root_err {
                                theme::error_wash()
                            } else {
                                theme::canvas()
                            })
                            .tooltip(text_tooltip(full_path_tip))
                            .child(icon_svg(
                                "icons/folder.svg",
                                14.0,
                                if root_err {
                                    theme::error()
                                } else {
                                    theme::ash()
                                },
                            ))
                            .child(if trimmed.is_empty() {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme::mono())
                                    .text_size(px(12.0))
                                    .text_color(theme::ash())
                                    .child(self.root_display.clone())
                                    .into_any_element()
                            } else {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .font_family(theme::mono())
                                    .text_size(px(12.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(theme::ash())
                                            .child(self.root_prefix.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .max_w_full()
                                            .flex_shrink_0()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::bone())
                                            .child(trimmed.to_owned()),
                                    )
                                    .into_any_element()
                            }),
                    )
                    .child(detail_text(
                        "Creates an empty folder here and opens it in Zeod.",
                    )),
            )
            .when_some(self.error.as_ref(), |col, err| {
                col.child(
                    div()
                        .px(px(chrome::COMPACT_GAP))
                        .py(px(chrome::SMALL_GAP))
                        .flex()
                        .flex_col()
                        .gap(px(chrome::SMALL_GAP))
                        .rounded(px(chrome::CONTROL_RADIUS))
                        .bg(theme::error_wash())
                        .child(
                            div()
                                .text_size(px(chrome::DETAIL_TEXT_SIZE))
                                .line_height(px(chrome::DETAIL_LINE_HEIGHT))
                                .text_color(theme::error())
                                .whitespace_normal()
                                .child(err.message().to_owned()),
                        )
                        .when(err.is_root_unavailable(), |box_el| {
                            box_el.child(
                                div().flex().child(
                                    action_button(
                                        "create-project-open-settings",
                                        "Open Settings",
                                        can_change,
                                    )
                                    .on_click_if(
                                        can_change,
                                        cx.listener(|_, _, _, cx| {
                                            cx.emit(CreateProjectEvent::OpenSettings)
                                        }),
                                    ),
                                ),
                            )
                        }),
                )
            })
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_cancel = !self.creating;
        let can_submit = self.can_submit();
        let submit_label = if self.creating {
            "Creating…"
        } else {
            "Create project"
        };
        div()
            .h(px(chrome::TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(chrome::COMPACT_GAP))
            .px(px(chrome::TOOLBAR_INSET))
            .border_t_1()
            .border_color(theme::edge())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(chrome::DETAIL_TEXT_SIZE))
                    .text_color(theme::ash())
                    .child("Enter to create · Esc to cancel"),
            )
            .child(
                action_button("create-project-cancel", "Cancel", can_cancel)
                    .track_focus(&self.cancel_stop.clone().tab_stop(can_cancel))
                    .on_click_if(
                        can_cancel,
                        cx.listener(|_, _, _, cx| cx.emit(CreateProjectEvent::Closed)),
                    ),
            )
            .child(
                button(
                    "create-project-submit",
                    submit_label,
                    ButtonVariant::Primary,
                    chrome::CONTROL_HEIGHT,
                    chrome::CONTROL_INSET,
                    can_submit,
                )
                .debug_selector(|| "create-project-submit".into())
                .font_weight(FontWeight::SEMIBOLD)
                .track_focus(&self.create_stop.clone().tab_stop(can_submit))
                .on_click_if(can_submit, cx.listener(|v, _, w, cx| v.submit(w, cx))),
            )
    }
}

impl Render for CreateProjectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp = window.viewport_size();
        let width = DIALOG_WIDTH.min((f32::from(vp.width) - chrome::DIALOG_MARGIN).max(320.0));
        div()
            .id("create-project-scrim")
            .key_context(DIALOG_CONTEXT)
            .track_focus(&self.focus)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::scrim())
            .occlude()
            .on_action(
                cx.listener(|v, _: &FocusNextControl, w, cx| v.step_dialog_focus(true, w, cx)),
            )
            .on_action(
                cx.listener(|v, _: &FocusPrevControl, w, cx| v.step_dialog_focus(false, w, cx)),
            )
            .on_action(cx.listener(|v, _: &gpui_component::input::Escape, _, cx| {
                if !v.creating {
                    cx.emit(CreateProjectEvent::Closed);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|_, _: &gpui_component::input::Enter, _, cx| {
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| v.on_dialog_key(e, w, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    if !v.creating {
                        cx.emit(CreateProjectEvent::Closed);
                    }
                }),
            )
            .child(
                div()
                    .id("create-project-dialog")
                    .debug_selector(|| "create-project-dialog".into())
                    .w(px(width))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(theme::floor())
                    .rounded(px(chrome::CONTROL_RADIUS))
                    .font_family(chrome::CHROME_FONT)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(chrome::CONTROL_TEXT_SIZE))
                    .line_height(px(chrome::CONTROL_LINE_HEIGHT))
                    .text_color(theme::bone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.header(cx))
                    .child(self.body(cx))
                    .child(self.footer(cx)),
            )
    }
}

fn section_label(text: &'static str) -> Div {
    detail_text(text).font_weight(FontWeight::SEMIBOLD)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{TestAppContext, deferred};

    use super::*;
    use crate::services::test_support::TestDir;

    struct Host {
        dialog: Entity<CreateProjectDialog>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .on_key_down(cx.listener(|_, _: &KeyDownEvent, _, _| {}))
                .child(deferred(self.dialog.clone()).with_priority(2))
        }
    }

    fn open_dialog<'a>(
        root_path: PathBuf,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<CreateProjectDialog>,
        Rc<RefCell<Vec<CreateProjectEvent>>>,
        &'a mut gpui::VisualTestContext,
    ) {
        let events: Rc<RefCell<Vec<CreateProjectEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&events);
        cx.update(gpui_component::init);
        cx.update(CreateProjectDialog::bind_keys);
        let dialog_slot: Rc<RefCell<Option<Entity<CreateProjectDialog>>>> =
            Rc::new(RefCell::new(None));
        let slot_for_init = Rc::clone(&dialog_slot);
        let (_, vcx) = cx.add_window_view(move |window, cx| {
            let dialog = cx.new(|cx| CreateProjectDialog::new(root_path, window, cx));
            cx.subscribe(&dialog, move |_, _, event, _| {
                recorded.borrow_mut().push(event.clone());
            })
            .detach();
            *slot_for_init.borrow_mut() = Some(dialog.clone());
            let host = cx.new(|_| Host { dialog });
            gpui_component::Root::new(host, window, cx)
        });
        let dialog = dialog_slot.borrow().clone().unwrap();
        (dialog, events, vcx)
    }

    #[gpui::test]
    async fn typing_and_submitting_creates_the_project_folder(cx: &mut TestAppContext) {
        let root = TestDir::new("create-project-dialog");
        let (dialog, events, vcx) = open_dialog(root.0.clone(), cx);

        vcx.run_until_parked();
        vcx.simulate_keystrokes("d e m o - a p p");
        vcx.run_until_parked();

        let typed = vcx.read_entity(&dialog, |d, _| d.name_text.clone());
        assert_eq!(typed, "demo-app");

        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();

        let expected = root.join("demo-app");
        assert!(expected.is_dir());
        let events = events.borrow();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], CreateProjectEvent::Created(p) if p.is_dir()));
    }

    #[gpui::test]
    async fn escape_while_typing_closes_the_dialog(cx: &mut TestAppContext) {
        let root = TestDir::new("create-project-escape");
        let (_dialog, events, vcx) = open_dialog(root.0.clone(), cx);

        vcx.run_until_parked();
        vcx.simulate_keystrokes("a b escape");
        vcx.run_until_parked();

        assert_eq!(*events.borrow(), vec![CreateProjectEvent::Closed]);
    }

    #[gpui::test]
    async fn tab_and_shift_tab_cycle_dialog_controls_and_wrap(cx: &mut TestAppContext) {
        let root = TestDir::new("create-project-tab");
        let (dialog, _events, vcx) = open_dialog(root.0.clone(), cx);
        vcx.run_until_parked();
        vcx.simulate_keystrokes("a p p");
        vcx.run_until_parked();

        let mut saw_close = false;
        let mut saw_cancel = false;
        let mut saw_submit = false;
        for _ in 0..10 {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            vcx.update_window_entity(&dialog, |d, w, cx| {
                assert!(d.focus.contains_focused(w, cx));
                saw_close |= d.first_stop.is_focused(w);
                saw_cancel |= d.cancel_stop.is_focused(w);
                saw_submit |= d.create_stop.is_focused(w);
            });
        }
        assert!(saw_close, "Close button must be reachable via Tab");
        assert!(saw_cancel, "Cancel button must be reachable via Tab");
        assert!(saw_submit, "Submit button must be reachable via Tab");

        vcx.update_window_entity(&dialog, |d, w, _| w.focus(&d.first_stop));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        vcx.update_window_entity(&dialog, |d, w, cx| {
            assert!(d.focus.contains_focused(w, cx));
            assert!(d.create_stop.is_focused(w));
        });
    }
}
