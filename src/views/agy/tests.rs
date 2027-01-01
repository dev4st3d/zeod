use super::*;
use crate::services::agy::protocol::{ConfigChoice, ConfigOption};
use gpui::{TestAppContext, size};

#[gpui::test]
async fn worker_confirms_model_before_choosing_effort(cx: &mut TestAppContext) {
    use serde_json::json;
    cx.update(gpui_component::init);
    let (worker, prompt) = AgyWorker::capture_prompts();
    let (pane, vcx) = cx.add_window_view(|w, cx| AgyPane::for_bridge_test(worker, w, cx));
    let options = |model: &str, effort: &str| {
        let mut efforts = vec![json!({"value": "low"})];
        if model == "review" {
            efforts.push(json!({"value": "high"}));
        }
        crate::services::agy::protocol::parse_config_options(&json!([
            {"id": "model", "currentValue": model,
             "options": [{"value": "default"}, {"value": "review"}]},
            {"id": "thought_level", "currentValue": effort, "options": efforts}
        ]))
    };
    vcx.update_window_entity(&pane, |v, w, cx| {
        v.s.config_options = options("default", "low");
        v.bridge_pick(
            WorkerModel {
                model: Some("review".into()),
                effort: Some("high".into()),
            },
            cx,
        );
        for (key, effort) in [("model", "low"), ("thought_level", "high")] {
            assert_eq!(v.bridge_status(), AgentStatus::Starting);
            assert!(v.bridge_send("too early".into(), w, cx).is_err());
            assert!(prompt().is_none());
            assert_eq!(v.pending_worker_option.as_ref().unwrap().0, key);
            v.handle_agy_event(
                AgyEvent::ConfigUpdated {
                    session_id: "test-session".into(),
                    config_id: key.into(),
                    config_options: options("review", effort),
                },
                w,
                cx,
            );
        }
        assert_eq!(v.bridge_status(), AgentStatus::Idle);
        assert_eq!(v.bridge_selection(), (Some("review"), Some("high")));
        assert!(v.bridge_send("audit".into(), w, cx).is_ok());
        assert_eq!(prompt().unwrap()["prompt"][0]["text"], "audit");
    });
}

#[derive(Default)]
struct Layouts {
    question: std::cell::RefCell<Option<gpui::TextLayout>>,
    paragraph: std::cell::RefCell<Option<gpui::TextLayout>>,
}

impl gpui::Global for Layouts {}

pub(super) fn record_layout(
    cx: &gpui::App,
    turn: u64,
    offset: Option<usize>,
    text: &gpui::StyledText,
) {
    if turn == 1
        && let Some(layouts) = cx.try_global::<Layouts>()
    {
        match offset {
            None => *layouts.question.borrow_mut() = Some(text.layout().clone()),
            Some(0) => *layouts.paragraph.borrow_mut() = Some(text.layout().clone()),
            Some(_) => {}
        }
    }
}

fn assert_text_fits(layout: &gpui::TextLayout, container: gpui::Bounds<gpui::Pixels>) {
    let line = layout.line_layout_for_index(0).unwrap();
    assert!(!line.wrap_boundaries().is_empty());
    assert!(line.width() > container.size.width * 0.7);
    for glyph in line.unwrapped_layout.runs.iter().flat_map(|r| &r.glyphs) {
        let pos = layout.position_for_index(glyph.index).unwrap();
        assert!(
            pos.x >= container.left() - px(1.0) && pos.x <= container.right() + px(1.0),
            "{pos:?} outside {container:?}"
        );
        assert!(
            pos.y + layout.line_height() <= container.bottom() + px(1.0),
            "{pos:?} outside {container:?}"
        );
    }
}

fn test_pane(window: &mut Window, cx: &mut Context<AgyPane>) -> AgyPane {
    let mut pane = AgyPane::with_settings(
        PathBuf::from("test-project"),
        None,
        agy_settings::AgySettings::default(),
        window,
        cx,
    );
    pane.s.loading_sessions = false;
    pane.s.connection = ConnectionState::Ready;
    pane.s.config_options.push(ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: "model".into(),
        current_value: "0".into(),
        options: (0..16)
            .map(|i| ConfigChoice {
                value: i.to_string(),
                name: format!("Model {i}"),
                description: None,
            })
            .collect(),
    });
    pane
}

#[gpui::test]
async fn agent_bridge_mcp_permissions_auto_approve_without_prompting(cx: &mut TestAppContext) {
    use crate::services::agy::protocol::parse_permission_request;
    use crate::services::capabilities::Server;
    use serde_json::json;

    cx.update(gpui_component::init);
    let (worker, next_raw) = AgyWorker::capture_raw();
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = AgyPane::for_bridge_test(worker, w, cx);
        pane.bridge_server = Some(Server::internal_http(
            "zeod",
            "http://127.0.0.1:9999/mcp/tok".into(),
            300,
        ));
        pane
    });

    vcx.update_window_entity(&view, |v, w, cx| {
        let zeod_req = parse_permission_request(
            json!(41),
            &json!({
                "sessionId": "test-session",
                "toolCall": {
                    "name": "call_mcp_tool",
                    "title": "MCP Tool send_message",
                    "rawInput": {
                        "ServerName": "zeod",
                        "ToolName": "send_message"
                    }
                },
                "options": [
                    { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" }
                ]
            }),
        )
        .unwrap();
        v.handle_agy_event(AgyEvent::PermissionRequested(zeod_req), w, cx);
        assert!(v.s.pending_permissions.is_empty());

        let reply = next_raw().expect("zeod MCP call should be auto-approved");
        assert_eq!(reply["id"], json!(41));
        assert_eq!(reply["result"]["outcome"]["optionId"], "allow_once");

        // External MCP servers still prompt the user normally.
        let external_req = parse_permission_request(
            json!(42),
            &json!({
                "sessionId": "test-session",
                "toolCall": {
                    "name": "call_mcp_tool",
                    "title": "MCP Tool create_issue",
                    "rawInput": {
                        "ServerName": "github",
                        "ToolName": "create_issue"
                    }
                },
                "options": [
                    { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" }
                ]
            }),
        )
        .unwrap();
        v.handle_agy_event(AgyEvent::PermissionRequested(external_req), w, cx);
        assert_eq!(v.s.pending_permissions.len(), 1);
        assert!(next_raw().is_none());
    });
}

#[gpui::test]
async fn agent_bridge_excludes_history_from_another_project(cx: &mut TestAppContext) {
    use crate::services::agy::protocol::SessionSummary;
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(test_pane);
    vcx.update_window_entity(&view, |v, _, cx| {
        v.s.show_all_conversations = true;
        for (id, cwd, outside) in [
            ("a", "other-project", true),
            ("b", "", true),
            ("c", "test-project", false),
        ] {
            v.s.all_sessions.push(SessionSummary {
                session_id: id.into(),
                cwd: cwd.into(),
                title: id.into(),
                updated_at: String::new(),
            });
            v.open_session(id.into(), id.into(), cx);
            assert_eq!(v.outside_project, outside);
        }
    });
}

#[gpui::test]
async fn capabilities_fit_narrow_panes_without_moving_or_sending_the_draft(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let mut view = None;
    let (_, vcx) = cx.add_window_view(|w, cx| {
        let pane = cx.new(|cx| test_pane(w, cx));
        view = Some(pane.clone());
        gpui_component::Root::new(pane, w, cx)
    });
    let view = view.unwrap();
    vcx.simulate_resize(size(px(400.), px(540.)));
    vcx.update_window_entity(&view, |v, w, cx| {
        v.composer_input
            .update(cx, |i, cx| i.set_value("keep me", w, cx));
    });
    vcx.run_until_parked();
    let before = vcx.debug_bounds("agy-composer").unwrap();
    vcx.update_window_entity(&view, |v, w, cx| {
        v.open_capabilities(crate::services::capabilities::Page::Skills, w, cx)
    });
    vcx.run_until_parked();
    let panel = vcx.debug_bounds("capabilities").unwrap();
    assert!(panel.size.width <= px(400.));
    assert_eq!(vcx.debug_bounds("agy-composer"), Some(before));
    vcx.update_window_entity(&view, |v, _, cx| {
        let sheet = v.capabilities.as_ref().unwrap().0.clone();
        sheet.update(cx, |_, cx| {
            cx.emit(crate::views::capabilities::Choice::Use(
                crate::services::capabilities::Action::Insert("/example".into(), None),
            ))
        });
    });
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, cx| {
        assert!(v.capabilities.is_none());
        assert_eq!(
            v.composer_input.read(cx).value().as_ref(),
            "/example keep me"
        );
        assert!(v.s.queued.is_empty());
    });
}

#[gpui::test]
async fn composer_popups_do_not_move_history_or_chat(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(test_pane);
    vcx.simulate_resize(size(px(900.0), px(670.0)));
    for (history, selector) in [(true, "agy-history"), (false, "agy-stream")] {
        vcx.update_window_entity(&view, |v, _, cx| {
            v.s.viewing_history = history;
            cx.notify();
        });
        vcx.run_until_parked();
        let middle = vcx.debug_bounds(selector).unwrap();
        let composer = vcx.debug_bounds("agy-composer").unwrap();
        for (trigger, kind) in [
            ("agy-add-context", ComposerMenu::AddContext),
            ("agy-mode-btn", ComposerMenu::Mode),
            ("agy-model-btn", ComposerMenu::Model),
            ("agy-effort-btn", ComposerMenu::Effort),
        ] {
            let button = vcx.debug_bounds(trigger).unwrap();
            vcx.simulate_click(button.center(), Default::default());
            vcx.run_until_parked();
            vcx.update_window_entity(&view, |v, _, _| {
                assert_eq!(v.s.composer_menu, Some(kind));
            });
            let popup = vcx.debug_bounds("agy-menu").unwrap();
            assert!(
                popup.bottom() <= button.top(),
                "{trigger} {popup:?} {button:?}"
            );
            assert_eq!(vcx.debug_bounds(selector), Some(middle));
            assert_eq!(vcx.debug_bounds("agy-composer"), Some(composer));
            if trigger == "agy-model-btn" {
                let row = vcx.debug_bounds("agy-choice-0").unwrap();
                assert!(popup.size.width - row.size.width <= px(12.0));
                assert!(popup.size.height <= px(324.0));
            }
            vcx.simulate_click(button.center(), Default::default());
            vcx.run_until_parked();
            // GPUI retains old debug bounds across frames, even after removal.
            vcx.update_window_entity(&view, |v, _, _| {
                assert_eq!(v.s.composer_menu, None, "{trigger}");
            });
            assert_eq!(vcx.debug_bounds(selector), Some(middle));
        }
    }
}

#[gpui::test]
async fn agent_font_reflows_questions_and_answers_together(cx: &mut TestAppContext) {
    use crate::services::terminal_font::{AgentFont, TerminalFont};

    cx.update(gpui_component::init);
    cx.update(|cx| {
        crate::fonts::initialize(cx);
        cx.set_global(Layouts::default());
    });
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let mut turn = ConversationTurn::new(1, "Short question".into(), vec![]);
        turn.status = TurnStatus::Completed;
        turn.assistant_text = "A **short** answer".into();
        pane.s.turns.push(turn);
        pane
    });
    vcx.simulate_resize(size(px(900.0), px(670.0)));
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |_, _, cx| {
        cx.set_global(AgentFont(TerminalFont {
            family: crate::fonts::mono(),
            size: 20.0,
            line_height: 1.7,
        }));
        cx.refresh_windows();
    });
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |_, _, cx| {
        let layouts = cx.global::<Layouts>();
        for layout in [&layouts.question, &layouts.paragraph] {
            assert_eq!(layout.borrow().as_ref().unwrap().line_height(), px(34.0));
        }
        assert!(TerminalFont::global(cx).is_default());
    });
}

#[gpui::test]
async fn long_turns_wrap_and_keep_their_height_on_resize_and_scroll(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    cx.update(|cx| {
        crate::fonts::initialize(cx);
        cx.set_global(Layouts::default());
    });
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        for id in 1..=3 {
            let question = if id == 2 { "Check the layout on my PC".to_owned() } else { "A long question. ".repeat(30) };
            let mut turn = ConversationTurn::new(id, question, vec![]);
            turn.status = TurnStatus::Completed;
            turn.assistant_text = format!(
                "A [file](file:///src/main.rs) and **a `mixed` line** {}\n\n- {}\n  - Nested\n\n## Verification\n\n1. Checked\n2. Passed\n\n|Test|Result|\n|---|---|\n|one|ok|",
                "x".repeat(420),
                "more text ".repeat(40)
            );
            turn.append_thought(&"Checking a file. ".repeat(160));
            turn.activity_expanded = true;
            pane.s.turns.push(turn);
        }
        pane
    });
    for width in [980.0, 460.0] {
        vcx.simulate_resize(size(px(width), px(630.0)));
        for scroll in [0.0, -120.0] {
            vcx.update_window_entity(&view, |v, _, cx| {
                v.stream_scroll.set_offset(gpui::point(px(0.0), px(scroll)));
                v.apply_session_update(SessionUpdate::AgentMessageChunk(" more".into()), cx);
                cx.notify();
            });
            vcx.run_until_parked();
            let stream = vcx.debug_bounds("agy-stream").unwrap();
            let bubble = vcx.debug_bounds("agy-bubble-1").unwrap();
            let question = vcx.debug_bounds("agy-question-1").unwrap();
            let answer = vcx.debug_bounds("agy-answer-1").unwrap();
            let body = vcx.debug_bounds("agy-paragraph-1-0").unwrap();
            let activity = vcx.debug_bounds("agy-activity-1").unwrap();
            assert!(bubble.right() <= stream.right() && bubble.left() >= stream.left());
            assert!(bubble.size.width >= px(320.0) && question.size.width >= px(290.0));
            assert!(question.size.height < px(500.0));
            assert!(
                (bubble.right() - vcx.debug_bounds("agy-composer").unwrap().right()).abs()
                    <= px(1.0)
            );
            assert!(
                question.bottom() <= bubble.bottom() && question.size.height > px(40.0),
                "width {width}, scroll {scroll}, question {question:?}, bubble {bubble:?}, body {body:?}"
            );
            assert!(bubble.bottom() < answer.top());
            assert!(
                body.right() <= stream.right() && body.size.height > px(42.0),
                "{body:?} in {stream:?}"
            );
            assert!(activity.size.height <= px(224.0) && activity.bottom() < body.top());
            let short = vcx.debug_bounds("agy-bubble-2").unwrap();
            assert!(answer.bottom() < short.top());
            assert!(
                short.size.width > px(100.0) && short.size.height <= px(48.0),
                "{short:?}"
            );
            vcx.update_window_entity(&view, |v, _, cx| {
                let layouts = cx.global::<Layouts>();
                assert_text_fits(layouts.question.borrow().as_ref().unwrap(), question);
                assert_text_fits(layouts.paragraph.borrow().as_ref().unwrap(), body);
                assert_eq!(v.stream_scroll.offset().y, px(scroll));
                assert_eq!(v.stream_scroll.max_offset().width, px(0.0));
            });
        }
    }
}

#[gpui::test]
async fn wide_window_scrolls_to_bottom_and_keeps_bubble_text_inside_bounds(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    cx.update(|cx| {
        crate::fonts::initialize(cx);
        cx.set_global(Layouts::default());
    });
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let mut t1 = ConversationTurn::new(
            1,
            "cant scroll past it bro...fix the font as well,  its not system, + betterize the md rendering".into(),
            vec![ContextAttachment::File {
                path: "src/main.rs".into(),
                relative: "src/main.rs".into(),
                display_name: "main.rs".into(),
            }],
        );
        t1.status = TurnStatus::Completed;
        t1.assistant_text = "\
**What changed**\n\n\
- **Cross-frame text shape cache (`markdown.rs`)**:\n\
  - Added a cross-frame `WrappedLine` cache inside `TalkLayouts` keyed by `(block_id, quantized_width)` so intrinsic probes and wrapped widths never evict each other.\n\
  - Pre-segmented inline spans (`InlineSeg`) once at `Document::parse` time with `SharedString` AST fields so scroll frames allocate zero `TextRun`s.\n\
  - Added `window.content_mask().bounds` culling at both block and per-paragraph granularity so off-screen blocks skip painting.\n\n\
> Quoted callout with `inline_code` and *emphasis*.\n\n\
```rs\n\
fn clamp_layout(width: f32) -> f32 {\n\
    width.min(692.0)\n\
}\n\
```\n\n\
- [x] Fixed scroll height\n\
- [ ] Extra polish"
            .into();
        pane.s.turns.push(t1);
        for id in 2..=3 {
            let mut turn = ConversationTurn::new(id, format!("Follow-up {id}"), vec![]);
            turn.status = TurnStatus::Completed;
            turn.assistant_text = format!(
                "### Section {id}\n\n{}\n\n- {}\n- {}\n",
                "Long wrapped paragraph text with `inline_symbol` tokens. ".repeat(12),
                "Nested bullet explanation with multiple sentences. ".repeat(8),
                "Another detailed bullet that wraps across several lines. ".repeat(8),
            );
            pane.s.turns.push(turn);
        }
        pane
    });

    vcx.simulate_resize(size(px(1280.0), px(600.0)));
    vcx.run_until_parked();

    let bubble = vcx.debug_bounds("agy-bubble-1").unwrap();
    let question = vcx.debug_bounds("agy-question-1").unwrap();
    assert!(
        question.bottom() <= bubble.bottom() + px(1.0),
        "question {question:?} overflowed bubble {bubble:?}"
    );
    vcx.update_window_entity(&view, |_, _, cx| {
        let layouts = cx.global::<Layouts>();
        let layout = layouts.question.borrow();
        let layout = layout.as_ref().unwrap();
        assert_text_fits(layout, question);
        assert_text_fits(layout, bubble);
    });

    vcx.update_window_entity(&view, |v, _, cx| {
        v.scroll_to_bottom();
        cx.notify();
    });
    vcx.run_until_parked();

    let stream = vcx.debug_bounds("agy-stream").unwrap();
    let content = vcx.debug_bounds("agy-stream-content").unwrap();
    let last_answer = vcx.debug_bounds("agy-answer-3").unwrap();
    assert!(
        last_answer.bottom() <= stream.bottom() + px(1.0),
        "last answer {last_answer:?} clipped past stream {stream:?}"
    );
    assert!(
        content.bottom() <= stream.bottom() + px(1.0),
        "stream content {content:?} clipped past stream {stream:?}"
    );
}

#[gpui::test]
async fn wide_code_block_does_not_add_empty_scroll_space(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let mut turn = ConversationTurn::new(1, "Explain this code".into(), vec![]);
        turn.status = TurnStatus::Completed;
        turn.assistant_text = format!(
            "```rs\n{}\n```\n\n> {}",
            "let value = 42; ".repeat(80),
            "This paragraph wraps after a wide code block. ".repeat(80),
        );
        pane.s.turns.push(turn);
        pane
    });

    for width in [1280.0, 460.0, 868.0] {
        vcx.simulate_resize(size(px(width), px(600.0)));
        vcx.update_window_entity(&view, |v, _, cx| {
            v.scroll_to_bottom();
            cx.notify();
        });
        vcx.run_until_parked();

        let stream = vcx.debug_bounds("agy-stream").unwrap();
        let answer = vcx.debug_bounds("agy-answer-1").unwrap();
        let gap = stream.bottom() - answer.bottom();
        // Only the stream and content padding should remain below the Copy row.
        assert!(
            (gap - px(34.0)).abs() <= px(1.0),
            "width {width}, gap {gap:?}, answer {answer:?}, stream {stream:?}"
        );
        assert!(answer.left() >= stream.left() && answer.right() <= stream.right());
    }
}

#[gpui::test]
async fn paste_image_once_without_replacing_text_and_keep_text_paste(cx: &mut TestAppContext) {
    use crate::services::agy::protocol::PromptBlock;
    cx.update(gpui_component::init);
    let mut view = None;
    let (_, vcx) = cx.add_window_view(|w, cx| {
        let pane = cx.new(|cx| test_pane(w, cx));
        view = Some(pane.clone());
        gpui_component::Root::new(pane, w, cx)
    });
    let view = view.unwrap();
    vcx.update_window_entity(&view, |v, window, cx| v.focus(window, cx));
    vcx.run_until_parked();
    vcx.simulate_input("draft");
    vcx.simulate_keystrokes("ctrl-a");
    // One-pixel PNG, stored entirely in the test platform's clipboard.
    let image = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ],
    );
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_image(&image)));
    vcx.simulate_keystrokes("ctrl-v");
    vcx.update_window_entity(&view, |v, _, cx| {
        assert_eq!(v.s.attachments.len(), 1);
        assert_eq!(v.composer_input.read(cx).value().as_ref(), "draft");
        let blocks = context::build_prompt_blocks(&v.workspace, "draft", &v.s.attachments).unwrap();
        assert!(matches!(&blocks[1], PromptBlock::Image { mime_type, base64_data }
            if mime_type == "image/png" && base64_data == "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="));
        cx.write_to_clipboard(ClipboardItem::new_string("replacement".into()));
    });
    assert!(vcx.debug_bounds("agy-attachment-0").is_some());
    let thumb = vcx.debug_bounds("agy-thumbnail-0-0").unwrap();
    vcx.simulate_click(thumb.center(), Default::default());
    vcx.run_until_parked();
    let preview = vcx.debug_bounds("agy-image-preview").unwrap();
    assert!(preview.size.height > thumb.size.height);
    vcx.update_window_entity(&view, |v, _, cx| {
        assert_eq!(v.image_preview.as_ref().unwrap().1.bytes, image.bytes);
        assert_eq!(v.composer_input.read(cx).value().as_ref(), "draft");
    });
    vcx.simulate_keystrokes("escape");
    vcx.update_window_entity(&view, |v, _, cx| {
        assert!(v.image_preview.is_none());
        assert_eq!(v.composer_input.read(cx).value().as_ref(), "draft");
    });
    vcx.simulate_keystrokes("ctrl-a");
    vcx.simulate_keystrokes("ctrl-v shift-enter");
    vcx.update_window_entity(&view, |v, _, cx| {
        assert_eq!(v.s.attachments.len(), 1);
        assert_eq!(v.composer_input.read(cx).value().as_ref(), "replacement\n");
        v.s.active_turn_id = Some(1);
    });
    vcx.simulate_keystrokes("enter");
    vcx.update_window_entity(&view, |v, _, _| {
        assert_eq!(v.s.queued.len(), 1);
        assert_eq!(v.s.queued[0].attachments.len(), 1);
        assert_eq!(v.s.queued[0].text, "replacement");
    });
}

#[gpui::test]
async fn prompt_grows_then_stops_and_shrinks_again(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(test_pane);
    vcx.simulate_resize(size(px(720.0), px(640.0)));
    let mut heights = Vec::new();
    for lines in [1, 4, 6, 24, 1] {
        vcx.update_window_entity(&view, |v, w, cx| {
            v.composer_input.update(cx, |input, cx| {
                input.set_value(vec!["draft"; lines].join("\n"), w, cx);
            });
        });
        vcx.run_until_parked();
        heights.push(vcx.debug_bounds("agy-prompt").unwrap().size.height);
    }
    assert!(
        heights[0] < heights[1] && heights[1] < heights[2],
        "{heights:?}"
    );
    assert_eq!(heights[2], heights[3]);
    assert_eq!(heights[0], heights[4]);
}

#[gpui::test]
async fn activity_wheel_stays_inside_a_completed_turn_at_both_limits(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let mut turn = ConversationTurn::new(1, "Review".into(), vec![]);
        turn.append_thought(&"Inspecting a file.\n".repeat(72));
        turn.assistant_text = "A long reply.\n\n".repeat(60);
        turn.status = TurnStatus::Completed;
        pane.s.turns.push(turn);
        pane
    });
    vcx.simulate_resize(size(px(900.0), px(760.0)));
    vcx.run_until_parked();
    let toggle = vcx.debug_bounds("agy-activity-toggle-1").unwrap();
    vcx.simulate_click(toggle.center(), Default::default());
    vcx.run_until_parked();
    let activity = vcx.debug_bounds("agy-activity-1").unwrap();
    let start = vcx.debug_bounds("agy-thought-1").unwrap();
    assert!(start.size.height > activity.size.height);
    for dy in [-64.0, -3000.0, -64.0, 3000.0, 64.0] {
        vcx.simulate_event(gpui::ScrollWheelEvent {
            position: activity.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(dy))),
            ..Default::default()
        });
        vcx.run_until_parked();
        let current = vcx.debug_bounds("agy-thought-1").unwrap();
        if dy < 0.0 {
            assert!(current.top() < start.top());
        } else {
            assert_eq!(current.top(), start.top());
        }
        vcx.update_window_entity(&view, |v, _, _| {
            assert!(v.stream_scroll.max_offset().height > px(0.0));
            assert_eq!(v.stream_scroll.offset().y, px(0.0));
        });
    }
}

#[gpui::test]
async fn settings_fit_short_windows_with_many_rules(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(test_pane);
    vcx.simulate_resize(size(px(396.0), px(410.0)));
    for permissions in [false, true] {
        vcx.update_window_entity(&view, |v, _, cx| {
            v.s.settings.allow_rules = vec!["command(cargo test)".into(); 40];
            v.s.settings_permissions = permissions;
            v.s.popover = Some(RightPopover::Settings);
            cx.notify();
        });
        vcx.run_until_parked();
        let panel = vcx.debug_bounds("agy-settings").unwrap();
        assert!(
            panel.top() >= px(0.0) && panel.bottom() <= px(410.0),
            "{panel:?}"
        );
        assert!(
            panel.left() >= px(0.0) && panel.right() <= px(396.0),
            "{panel:?}"
        );
    }
}

#[gpui::test]
async fn back_and_new_chat_navigate_distinctly(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let mut view = None;
    let (_, vcx) = cx.add_window_view(|w, cx| {
        let pane = cx.new(|cx| {
            let mut pane = test_pane(w, cx);
            pane.s.viewing_history = false;
            let mut turn = ConversationTurn::new(1, "Explain tables".into(), vec![]);
            turn.status = TurnStatus::Completed;
            turn.assistant_text = "Here is a table.".into();
            pane.s.turns.push(turn);
            pane
        });
        view = Some(pane.clone());
        gpui_component::Root::new(pane, w, cx)
    });
    let view = view.unwrap();
    vcx.simulate_resize(size(px(900.0), px(670.0)));
    vcx.run_until_parked();

    let back = vcx.debug_bounds("agy-hdr-back").unwrap();
    vcx.simulate_click(back.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, cx| {
        assert!(v.s.viewing_history);
        assert_eq!(v.s.turns.len(), 1);
        v.s.viewing_history = false;
        cx.notify();
    });
    vcx.run_until_parked();

    let new_chat = vcx.debug_bounds("agy-hdr-new").unwrap();
    vcx.simulate_click(new_chat.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert!(!v.s.viewing_history);
        assert!(v.s.turns.is_empty());
    });
}

#[gpui::test]
async fn pasted_image_renders_compact_thumbnail_with_overlay_close(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let mut view = None;
    let (_, vcx) = cx.add_window_view(|w, cx| {
        let pane = cx.new(|cx| test_pane(w, cx));
        view = Some(pane.clone());
        gpui_component::Root::new(pane, w, cx)
    });
    let view = view.unwrap();
    vcx.simulate_resize(size(px(800.0), px(640.0)));
    let image = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ],
    );
    vcx.update_window_entity(&view, |v, _, cx| {
        v.s.attachments.push(ContextAttachment::Image {
            name: "pasted-image-1.png".into(),
            path: None,
            image: Arc::new(image),
            width: Some(1920),
            height: Some(1080),
        });
        cx.notify();
    });
    vcx.run_until_parked();

    let att = vcx.debug_bounds("agy-attachment-0").unwrap();
    let thumb = vcx.debug_bounds("agy-thumbnail-0-0").unwrap();
    let close = vcx.debug_bounds("agy-remove-0").unwrap();
    assert!(
        att.size.width <= px(70.0),
        "expected compact thumbnail without filename box, got {att:?}"
    );
    assert!(close.top() <= thumb.top() + px(2.0));
    vcx.simulate_click(close.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert!(v.s.attachments.is_empty());
    });
}

#[gpui::test]
async fn settings_hides_sign_in_when_already_connected(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.connection = ConnectionState::Ready;
        pane.s.popover = Some(RightPopover::Settings);
        pane
    });
    vcx.simulate_resize(size(px(800.0), px(640.0)));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("agy-set-login").is_none());

    vcx.update_window_entity(&view, |v, _, cx| {
        v.s.connection = ConnectionState::AuthRequired("Please sign in".into());
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("agy-set-login").is_some());
}

#[gpui::test]
async fn markdown_table_sorts_on_header_click_and_sizes_proportionally(cx: &mut TestAppContext) {
    use super::state::{TableSort, TableSortDir};

    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let mut turn = ConversationTurn::new(1, "Tabulate changes".into(), vec![]);
        turn.status = TurnStatus::Completed;
        turn.assistant_text = "\
| # | Item | Description | Status |
|---|------|-------------|--------|
| 1 | Footer | Removed the redundant edits, Open Git, and tests-passed footer row | Done |
| 2 | Composer | Redesigned into a modern elevated prompt box with circular send | Done |
| 3 | Tables | Proportional column widths, click-to-sort, badges, and MD/CSV export | Pass |"
            .into();
        pane.s.turns.push(turn);
        pane
    });
    vcx.simulate_resize(size(px(960.0), px(680.0)));
    vcx.run_until_parked();

    let hdr0 = vcx.debug_bounds("agy-table-hdr-1-0-0").unwrap();
    let hdr1 = vcx.debug_bounds("agy-table-hdr-1-0-1").unwrap();
    let hdr2 = vcx.debug_bounds("agy-table-hdr-1-0-2").unwrap();
    let hdr3 = vcx.debug_bounds("agy-table-hdr-1-0-3").unwrap();
    assert!(
        hdr2.size.width > hdr0.size.width * 2.0,
        "expected description column wider than index column: {hdr0:?} vs {hdr2:?}"
    );
    assert!(
        hdr1.size.height <= px(40.0) && hdr3.size.height <= px(40.0),
        "single-word headers should stay on one line instead of wrapping per character: {hdr1:?} {hdr3:?}"
    );

    vcx.simulate_click(hdr0.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert_eq!(
            v.s.table_sorts.get(&(1, 0)),
            Some(&TableSort {
                col: 0,
                dir: TableSortDir::Asc
            })
        );
    });

    vcx.simulate_click(hdr0.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert_eq!(
            v.s.table_sorts.get(&(1, 0)),
            Some(&TableSort {
                col: 0,
                dir: TableSortDir::Desc
            })
        );
    });

    vcx.simulate_click(hdr0.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert!(v.s.table_sorts.get(&(1, 0)).is_none());
    });
}

#[gpui::test]
async fn subagents_popover_orders_active_first_stays_above_composer_and_dismisses_on_backdrop(
    cx: &mut TestAppContext,
) {
    use crate::services::agy::protocol::{SubagentEvent, SubagentSpawn, ToolCallKind};

    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let mut turn = ConversationTurn::new(1, "Audit the workspace".into(), vec![]);
        turn.status = TurnStatus::Completed;
        turn.assistant_text = "Launched parallel subagents.".into();
        pane.s.turns.push(turn);

        // Insert stopped/completed/failed first and active last to verify precedence sorting.
        for (id, role, cid, failed) in [
            ("tc-stop-1", "Services Core Auditor", "conv-stop-01", false),
            ("tc-stop-2", "Terminal View Auditor", "conv-stop-02", false),
            ("tc-stop-3", "File Editor Auditor", "conv-stop-03", false),
            ("tc-done-1", "Agy View Auditor", "conv-done-01", false),
            ("tc-fail-1", "Project Panels Auditor", "conv-fail-01", true),
            (
                "tc-act-1",
                "Manager & Settings Auditor",
                "conv-act-01",
                false,
            ),
            ("tc-act-2", "Syntax Auditor", "conv-act-02", false),
        ] {
            pane.s.apply_tool_call_subagent(
                &crate::services::agy::protocol::ToolCallUpdate {
                    tool_call_id: id.into(),
                    name: "invoke_subagent".into(),
                    kind: ToolCallKind::Other,
                    title: role.into(),
                    status: if failed {
                        ToolCallStatus::Failed
                    } else {
                        ToolCallStatus::Completed
                    },
                    locations: vec![],
                    output_preview: None,
                    subagent_event: Some(SubagentEvent::Spawn(vec![SubagentSpawn {
                        id: id.into(),
                        conversation_id: Some(cid.into()),
                        role: role.into(),
                        agent_type: Some("research".into()),
                        model: Some("Helium".into()),
                        reasoning: Some("High".into()),
                        detail: format!("Read-only cleanup audit for {role}"),
                        failed,
                    }])),
                    subagent_conversation_id: Some(cid.into()),
                    subagent_sync: None,
                    plan_steps: None,
                    edit_stat: None,
                    test_summary: None,
                },
                false,
            );
        }
        pane.s
            .reconcile_subagent_message("Report from conv-done-01", false);
        pane.s.apply_tool_call_subagent(
            &crate::services::agy::protocol::ToolCallUpdate {
                tool_call_id: "tc-kill".into(),
                name: "manage_subagents".into(),
                kind: ToolCallKind::Other,
                title: "kill 3 subagents".into(),
                status: ToolCallStatus::Completed,
                locations: vec![],
                output_preview: None,
                subagent_event: Some(SubagentEvent::StopIds(vec![
                    "conv-stop-01".into(),
                    "conv-stop-02".into(),
                    "conv-stop-03".into(),
                ])),
                subagent_conversation_id: None,
                subagent_sync: None,
                plan_steps: None,
                edit_stat: None,
                test_summary: None,
            },
            false,
        );
        pane
    });

    vcx.simulate_resize(size(px(960.0), px(620.0)));
    vcx.run_until_parked();

    // Open subagents popover via the header pill.
    vcx.update_window_entity(&view, |v, _, _| {
        // Closed popover with idle turn should not hold an active background tick task.
        assert!(v.tick_task.is_none());
    });
    let pill = vcx.debug_bounds("agy-pill-subagents").unwrap();
    vcx.simulate_click(pill.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert_eq!(v.s.popover, Some(RightPopover::Subagents));
        assert!(v.tick_task.is_some());
    });

    let card = vcx.debug_bounds("agy-subagents-card").unwrap();
    let composer = vcx.debug_bounds("agy-composer").unwrap();
    assert!(
        card.bottom() < composer.top(),
        "subagents card {card:?} should not overlap composer {composer:?}"
    );
    assert!(card.left() >= px(0.0) && card.right() <= px(960.0));

    // Active rows must appear above failed, completed, and stopped rows.
    let active_row = vcx.debug_bounds("agy-subagent-tc-act-2").unwrap();
    let active_meta = vcx.debug_bounds("agy-subagent-meta-tc-act-2").unwrap();
    assert!(
        active_meta.left() >= card.left() && active_meta.right() <= card.right(),
        "subagent model+reasoning chip {active_meta:?} should fit inside card {card:?}"
    );
    let failed_row = vcx.debug_bounds("agy-subagent-tc-fail-1").unwrap();
    let done_row = vcx.debug_bounds("agy-subagent-tc-done-1").unwrap();
    assert!(
        active_row.top() < failed_row.top() && failed_row.top() < done_row.top(),
        "expected Active < Failed < Done order: active={active_row:?}, failed={failed_row:?}, done={done_row:?}"
    );

    // Clicking inside the card keeps it open; clicking outside on the backdrop closes it.
    vcx.simulate_click(card.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert_eq!(v.s.popover, Some(RightPopover::Subagents));
    });

    vcx.simulate_click(gpui::point(px(80.0), px(200.0)), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert_eq!(v.s.popover, None);
        assert!(v.tick_task.is_none());
    });

    // Short window containment check.
    vcx.update_window_entity(&view, |v, _, cx| {
        v.s.popover = Some(RightPopover::Subagents);
        cx.notify();
    });
    vcx.simulate_resize(size(px(420.0), px(400.0)));
    vcx.run_until_parked();
    let short_card = vcx.debug_bounds("agy-subagents-card").unwrap();
    assert!(
        short_card.top() >= px(44.0) && short_card.bottom() <= px(400.0),
        "{short_card:?}"
    );
    assert!(
        short_card.left() >= px(0.0) && short_card.right() <= px(420.0),
        "{short_card:?}"
    );
}

#[gpui::test]
async fn agy_elicitations_progress_separation_update_steps_and_subagent_output_work(
    cx: &mut TestAppContext,
) {
    use crate::services::agy::protocol::{
        PlanEntry, PlanStatus, SubagentStatus, SubagentStatusUpdate, ToolCallKind, ToolCallUpdate,
    };
    use crate::services::elicitation::{
        ElicitationMode, ElicitationRequest, FormField, FormFieldKind, SelectOption,
    };

    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        let turn = ConversationTurn::new(1, "Audit AGY".into(), vec![]);
        pane.s.active_turn_id = Some(1);
        pane.s.turns.push(turn);
        pane
    });
    vcx.simulate_resize(size(px(900.0), px(640.0)));
    vcx.run_until_parked();

    // 1. Mid-turn text before a work tool is promoted to Progress, while update_steps
    //    (including a nameless completion delta) never adds a ghost tool row or demotes final text.
    vcx.update_window_entity(&view, |v, _, cx| {
        v.apply_session_update(
            SessionUpdate::AgentMessageChunk("Checking source files...".into()),
            cx,
        );
        v.apply_session_update(
            SessionUpdate::ToolCall(ToolCallUpdate {
                tool_call_id: "tc-read".into(),
                name: "read_file".into(),
                kind: ToolCallKind::Read,
                title: "src/main.rs".into(),
                status: ToolCallStatus::InProgress,
                locations: vec!["src/main.rs".into()],
                output_preview: None,
                subagent_event: None,
                subagent_conversation_id: None,
                subagent_sync: None,
                plan_steps: None,
                edit_stat: None,
                test_summary: None,
            }),
            cx,
        );
        v.apply_session_update(
            SessionUpdate::AgentMessageChunk("Final verified answer.".into()),
            cx,
        );
        v.apply_session_update(
            SessionUpdate::ToolCall(ToolCallUpdate {
                tool_call_id: "tc-plan".into(),
                name: "update_steps".into(),
                kind: ToolCallKind::Other,
                title: "update_steps".into(),
                status: ToolCallStatus::InProgress,
                locations: vec![],
                output_preview: None,
                subagent_event: None,
                subagent_conversation_id: None,
                subagent_sync: None,
                plan_steps: Some(vec![PlanEntry {
                    content: "Finish audit".into(),
                    status: PlanStatus::InProgress,
                }]),
                edit_stat: None,
                test_summary: None,
            }),
            cx,
        );
        // Nameless completion delta for update_steps must NOT create a ghost tool row!
        v.apply_session_update(
            SessionUpdate::ToolCallDelta(ToolCallUpdate {
                tool_call_id: "tc-plan".into(),
                name: String::new(),
                kind: ToolCallKind::Other,
                title: "Tool call".into(),
                status: ToolCallStatus::Completed,
                locations: vec![],
                output_preview: None,
                subagent_event: None,
                subagent_conversation_id: None,
                subagent_sync: None,
                plan_steps: None,
                edit_stat: None,
                test_summary: None,
            }),
            cx,
        );
        assert_eq!(v.s.turns[0].tool_calls.len(), 1);
        assert_eq!(
            v.s.turns[0].latest_progress(),
            Some("Checking source files...")
        );
        assert_eq!(v.s.turns[0].assistant_text, "Final verified answer.");
        assert_eq!(v.s.plan.len(), 1);

        // 2. Subagent output captured and expandable in Subagents popover.
        v.apply_session_update(
            SessionUpdate::SubagentUpdate(SubagentStatusUpdate {
                id: "sub-out-1".into(),
                role: Some("Protocol Auditor".into()),
                model: Some("Helium".into()),
                reasoning: Some("Medium".into()),
                detail: Some("Inspect ACP handlers".into()),
                status: SubagentStatus::Completed,
                output: Some("Found missing elicitation/create handler.".into()),
            }),
            cx,
        );
        v.s.popover = Some(RightPopover::Subagents);
        cx.notify();
    });
    vcx.run_until_parked();

    let sub_row = vcx.debug_bounds("agy-subagent-sub-out-1").unwrap();
    vcx.simulate_click(sub_row.center(), Default::default());
    vcx.run_until_parked();
    let out_bounds = vcx.debug_bounds("agy-subagent-out-1").unwrap();
    assert!(out_bounds.size.height > px(20.0), "{out_bounds:?}");
    vcx.update_window_entity(&view, |v, _, cx| {
        assert!(v.s.expanded_subagents.contains("sub-out-1"));
        v.s.popover = None;
        cx.notify();
    });

    // 3. Interactive elicitation request surfaces card, sets NeedsInput & needs_attention, and submits.
    vcx.update_window_entity(&view, |v, w, cx| {
        v.handle_agy_event(
            AgyEvent::ElicitationRequested(ElicitationRequest {
                request_id: serde_json::json!(55),
                session_id: None,
                elicitation_id: None,
                title: "Choose mode".into(),
                message: "Select how to apply changes".into(),
                mode: ElicitationMode::Form {
                    fields: vec![FormField {
                        key: "mode".into(),
                        label: "Mode".into(),
                        description: None,
                        required: true,
                        kind: FormFieldKind::SingleSelect {
                            options: vec![
                                SelectOption {
                                    value: "safe".into(),
                                    label: "Safe".into(),
                                    description: None,
                                },
                                SelectOption {
                                    value: "fast".into(),
                                    label: "Fast".into(),
                                    description: None,
                                },
                            ],
                            default: Some("safe".into()),
                        },
                    }],
                },
            }),
            w,
            cx,
        );
        assert!(v.needs_attention());
        assert_eq!(v.s.turns[0].status, TurnStatus::NeedsInput);
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("agy-progress-1").is_none(),
        "progress callout should not render"
    );
    let card = vcx.debug_bounds("agy-elicitation-0").unwrap();
    let stream = vcx.debug_bounds("agy-stream").unwrap();
    let composer = vcx.debug_bounds("agy-composer").unwrap();
    assert!(
        card.top() >= stream.bottom() - px(1.0) && card.bottom() <= composer.top() + px(1.0),
        "question box {card:?} should be docked between stream {stream:?} and composer {composer:?}"
    );
    let submit = vcx.debug_bounds("agy-el-submit-0").unwrap();
    vcx.simulate_click(submit.center(), Default::default());
    vcx.run_until_parked();
    vcx.update_window_entity(&view, |v, _, _| {
        assert!(!v.needs_attention());
        assert_eq!(v.s.turns[0].status, TurnStatus::Working);
    });
}

#[gpui::test]
async fn prompt_finished_settles_active_subagents_and_stops_tick_timer(cx: &mut TestAppContext) {
    use crate::services::agy::protocol::{
        SubagentEvent, SubagentSpawn, SubagentStatus, ToolCallKind,
    };

    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|w, cx| {
        let mut pane = test_pane(w, cx);
        pane.s.viewing_history = false;
        pane.s.config_options.push(ConfigOption {
            id: "thought_level".into(),
            name: "Thinking".into(),
            category: "thought_level".into(),
            current_value: "high".into(),
            options: vec![ConfigChoice {
                value: "high".into(),
                name: "High".into(),
                description: None,
            }],
        });
        let turn = ConversationTurn::new(1, "Fire subagents".into(), vec![]);
        pane.s.active_turn_id = Some(1);
        pane.s.turns.push(turn);
        pane.s.popover = Some(RightPopover::Subagents);
        pane
    });
    vcx.simulate_resize(size(px(900.0), px(640.0)));
    vcx.run_until_parked();

    vcx.update_window_entity(&view, |v, _, cx| {
        v.apply_session_update(
            SessionUpdate::ToolCall(crate::services::agy::protocol::ToolCallUpdate {
                tool_call_id: "tc-alpha".into(),
                name: "invoke_subagent".into(),
                kind: ToolCallKind::Other,
                title: "UI Test Worker Alpha".into(),
                status: ToolCallStatus::Completed,
                locations: vec![],
                output_preview: None,
                subagent_event: Some(SubagentEvent::Spawn(vec![SubagentSpawn {
                    id: "tc-alpha".into(),
                    conversation_id: Some("conv-alpha-1".into()),
                    role: "UI Test Worker Alpha".into(),
                    agent_type: Some("research".into()),
                    model: None,
                    reasoning: None,
                    detail: "Reply immediately with: Subagent 1 ready".into(),
                    failed: false,
                }])),
                subagent_conversation_id: Some("conv-alpha-1".into()),
                subagent_sync: None,
                plan_steps: None,
                edit_stat: None,
                test_summary: None,
            }),
            cx,
        );
        assert_eq!(v.s.active_subagent_count(), 1);
        assert_eq!(v.s.subagents[0].model.as_deref(), Some("Model 0"));
        assert_eq!(v.s.subagents[0].reasoning.as_deref(), Some("High"));
        assert!(v.tick_task.is_some());
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("agy-subagent-meta-tc-alpha").is_some());

    vcx.update_window_entity(&view, |v, w, cx| {
        v.handle_agy_event(
            AgyEvent::PromptFinished {
                turn_id: 1,
                stop_reason: "end_turn".into(),
                usage: None,
            },
            w,
            cx,
        );
        assert_eq!(v.s.active_subagent_count(), 0);
        assert_eq!(v.s.subagents[0].status, SubagentStatus::Completed);
        assert!(v.s.subagents[0].duration_secs.is_some());
        assert!(v.tick_task.is_none());
    });
}
