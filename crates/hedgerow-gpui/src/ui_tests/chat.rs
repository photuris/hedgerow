//! Headless UI tests for the chat view and composer: opening/arrival read
//! tracking, raw Enter delivery, draft isolation across nodes and replaced
//! channels, Retry guards, keyboard shortcuts, sender bubble markers,
//! Shift+Enter newlines, and IME composition guards.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, ElementId, Entity, EntityInputHandler as _, Focusable as _, InputEvent as _,
    KeyDownEvent, KeyUpEvent, Keystroke, Role, TestAppContext,
    component::input::TextareaState,
    px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::model::{DeliveryStatus, Direction, NewMessage, ThreadId};
use hedgerow_core::radio::{FakeFailure, FakeRadio, FakeSent};
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, WAIT, button, device, in_app, other_node, raw_click, raw_keys, raw_text, settle,
    setup, texts_in, value_of, wait_session,
};
use crate::app;

/// A `sender_ts` no earlier push used, so the store never folds two messages.
fn fresh_ts() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(2_100_000_000);

    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// An incoming message for channel 0.
fn incoming(text: &str) -> NewMessage {
    NewMessage {
        thread: ThreadId::Channel(0),
        direction: Direction::In,
        sender: Some("Review".into()),
        text: text.into(),
        sender_ts: fresh_ts(),
        received_at: app::now_secs(),
        path_len: None,
        snr: None,
        status: DeliveryStatus::Received,
    }
}

/// The direct thread with the demo contact Alice.
fn alice() -> ThreadId {
    ThreadId::Contact("a1".repeat(6))
}

/// The unread count of channel 0.
fn channel_unread(cx: &mut TestAppContext, f: &Fixture) -> u32 {
    cx.update(|cx| {
        let ui = f.ui.read(cx);
        let node = ui.node.clone().unwrap();

        ui.store
            .threads(&node)
            .unwrap()
            .into_iter()
            .find(|t| t.thread == ThreadId::Channel(0))
            .unwrap()
            .unread
    })
}

/// Opens channel 0, focuses its composer, and returns the composer's
/// [`TextareaState`] entity.
fn open_composer(cx: &mut TestAppContext, f: &Fixture) -> Entity<TextareaState> {
    in_app(cx, f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);
    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
    })
    .expect("focus composer");
    settle(cx, f.window);

    cx.update(|cx| {
        f.shell
            .read(cx)
            .composer_input(cx)
            .expect("mounted composer input")
    })
}

/// The channel texts the fake radio was asked to send.
fn sent_channel_texts(fake: &FakeRadio) -> Vec<String> {
    fake.state()
        .sent
        .iter()
        .filter_map(|m| match m {
            FakeSent::Channel { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The title painted inside the chat header.
fn chat_title(cx: &mut TestAppContext, f: &Fixture) -> String {
    texts_in(cx, f.window, "pane-title").join("")
}

/// Waits in real time (without pumping GPUI) until slot 0 on `node` holds
/// `secret` in the store.
fn wait_channel_secret(cx: &mut TestAppContext, f: &Fixture, node: &str, secret: [u8; 16]) {
    let deadline = Instant::now() + WAIT;

    loop {
        let matched = cx.update(|cx| {
            f.ui.read(cx)
                .store
                .channels(node)
                .unwrap()
                .iter()
                .any(|c| c.idx == 0 && c.secret == secret)
        });

        if matched {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "channel 0 secret did not update to {secret:02x?} within {WAIT:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Returns the row ids of every rendered `("msg", id)` bubble in the window.
fn rendered_msg_ids(cx: &mut TestAppContext, f: &Fixture) -> Vec<i64> {
    cx.update_window(f.window, |_, window, _| {
        window
            .elements()
            .into_iter()
            .filter_map(|el| match el.path().last() {
                Some(ElementId::NamedInteger(name, id)) if name.as_ref() == "msg" => {
                    i64::try_from(*id).ok()
                }
                _ => None,
            })
            .collect()
    })
    .expect("read rendered message ids")
}

/// Returns the row ids of every rendered incoming `("incoming", id)` bubble in
/// the window.
fn incoming_bubble_ids(cx: &mut TestAppContext, f: &Fixture) -> Vec<i64> {
    cx.update_window(f.window, |_, window, _| {
        window
            .elements()
            .into_iter()
            .filter_map(|el| match el.path().last() {
                Some(ElementId::NamedInteger(name, id)) if name.as_ref() == "incoming" => {
                    i64::try_from(*id).ok()
                }
                _ => None,
            })
            .collect()
    })
    .expect("read rendered incoming message ids")
}

/// The sender of the stored channel 0 message behind row `id`.
fn sender_of(cx: &mut TestAppContext, f: &Fixture, node: &str, id: i64) -> Option<String> {
    cx.update(|cx| {
        f.ui.read(cx)
            .store
            .messages(node, &ThreadId::Channel(0), 100)
            .unwrap()
            .into_iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("stored channel 0 message {id} missing"))
            .sender
    })
}

/// Returns the element id of the unique visible `Retry` button.
fn retry_button_id(cx: &mut TestAppContext, f: &Fixture) -> ElementId {
    let retry = button(cx, f.window, "Retry", false);

    assert!(retry.visible(), "Retry button must be visible");

    retry
        .path()
        .last()
        .cloned()
        .expect("Retry button has an element id")
}

#[gpui_kit::test]
fn incoming_between_open_read_and_initial_snapshot_is_read_when_focused(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = cx.update(|cx| f.ui.read(cx).node.clone().unwrap());

    // `select` runs; the session commits a message before the chat has
    // rendered its first snapshot.
    in_app(cx, &f, |ui, cx| {
        ui.select(ThreadId::Channel(0), cx);
        ui.store
            .insert_message(&node, &incoming("arrived during opening"))
            .unwrap();
        ui.bump(cx);
    });
    settle(cx, f.window);

    assert_eq!(
        channel_unread(cx, &f),
        0,
        "a message that lands while the thread opens must be read in the focused thread"
    );
}

#[gpui_kit::test]
fn incoming_after_mount_is_read_in_focused_thread(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = cx.update(|cx| f.ui.read(cx).node.clone().unwrap());

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);
    in_app(cx, &f, |ui, cx| {
        ui.store
            .insert_message(&node, &incoming("arrived after mount"))
            .unwrap();
        ui.bump(cx);
    });
    settle(cx, f.window);

    assert_eq!(channel_unread(cx, &f), 0);
}

#[gpui_kit::test]
fn enter_uses_the_current_input_before_the_next_render(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let input = open_composer(cx, &f);

    // Desktop delivers the input edit and the Enter without a render between.
    raw_text(cx, f.window, &input, "current text");
    raw_keys(cx, f.window, &["enter"]);
    settle(cx, f.window);

    assert_eq!(sent_channel_texts(&f.fake), ["current text"]);
}

#[gpui_kit::test]
fn enter_sends_after_input_has_rendered(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let input = open_composer(cx, &f);

    raw_text(cx, f.window, &input, "current text");
    cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    raw_keys(cx, f.window, &["enter"]);
    settle(cx, f.window);

    assert_eq!(sent_channel_texts(&f.fake), ["current text"]);
}

#[gpui_kit::test]
fn enter_keeps_new_edit_when_the_previous_render_had_text(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let input = open_composer(cx, &f);

    raw_text(cx, f.window, &input, "previous text");
    cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    raw_text(cx, f.window, &input, "current text");
    raw_keys(cx, f.window, &["enter"]);
    settle(cx, f.window);

    assert_eq!(sent_channel_texts(&f.fake), ["current text"]);
}

#[gpui_kit::test]
fn enter_sends_nothing_once_the_radio_is_gone(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let input = open_composer(cx, &f);

    raw_text(cx, f.window, &input, "too late");
    cx.update_window(f.window, |_, window, cx| {
        window.render_frame(cx);
        // Apply disconnect and dispatch Enter in one window update so no frame
        // redraws to disable the textarea between them.
        f.ui.update(cx, |ui, cx| ui.apply_state(ConnState::Disconnected, cx));

        let key = Keystroke::parse_with_os("enter", cx.platform_info().os)
            .expect("valid enter keystroke");

        window.dispatch_event(
            KeyDownEvent {
                keystroke: key.clone(),
                is_held: false,
                prefer_character_input: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(KeyUpEvent { keystroke: key }.to_platform_input(), cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(sent_channel_texts(&f.fake).is_empty());
}

#[gpui_kit::test]
fn chat_draft_does_not_cross_nodes(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_composer(cx, &f);
    cx.update_window(f.window, |_, window, cx| {
        window.input("private draft for first radio", cx);
    })
    .unwrap();
    settle(cx, f.window);

    f.session.send(Command::Disconnect);
    settle(cx, f.window);

    {
        let mut radio = f.fake.state();

        radio.device.node_id = other_node();
        radio.channels[0].name = "Other radio channel".into();
        radio.channels[0].secret = [7; 16];
    }

    f.session.send(Command::Connect);
    settle(cx, f.window);
    assert_eq!(device(cx, &f).node_id, other_node());
    assert_eq!(chat_title(cx, &f), "Other radio channel");
    assert_eq!(value_of(cx, f.window, "composer"), "");

    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        sent_channel_texts(&f.fake).is_empty(),
        "a draft for the first radio was sent on the second: {:?}",
        f.fake.state().sent
    );
}

#[gpui_kit::test]
fn chat_draft_does_not_cross_channels_in_one_slot(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_composer(cx, &f);
    cx.update_window(f.window, |_, window, cx| {
        window.input("draft for the public channel", cx);
    })
    .unwrap();
    settle(cx, f.window);

    {
        let mut radio = f.fake.state();

        radio.channels[0].name = "Replacement".into();
        radio.channels[0].secret = [7; 16];
    }

    f.session.send(Command::Refresh);
    settle(cx, f.window);
    assert_eq!(chat_title(cx, &f), "Replacement");
    assert_eq!(value_of(cx, f.window, "composer"), "");

    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        sent_channel_texts(&f.fake).is_empty(),
        "a draft typed for one channel was sent to its replacement: {:?}",
        f.fake.state().sent
    );
}

#[gpui_kit::test]
fn chat_send_is_refused_when_slot_changed_before_ui_consumes_updates(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;

    open_composer(cx, &f);
    cx.update_window(f.window, |_, window, cx| {
        window.input("draft for the public channel", cx);
    })
    .unwrap();
    settle(cx, f.window);

    f.fake.state().channels[0].secret = [7; 16];
    f.session.send(Command::Refresh);
    wait_channel_secret(cx, &f, &node, [7; 16]);

    // Precondition: the UI has not consumed the refresh yet.
    assert_eq!(chat_title(cx, &f), "Public");
    assert_eq!(
        value_of(cx, f.window, "composer"),
        "draft for the public channel"
    );

    raw_keys(cx, f.window, &["enter"]);
    settle(cx, f.window);

    assert!(
        sent_channel_texts(&f.fake).is_empty(),
        "a draft was sent to a channel that replaced the one it was typed for: {:?}",
        f.fake.state().sent
    );
}

/// Retry from an old bubble must carry its original node.
#[gpui_kit::test]
fn r2_retry_refuses_stale_node(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;

    open_composer(cx, &f);
    f.fake.state().fail_call = Some((
        "send_channel_text".into(),
        FakeFailure::Rejected("test".into()),
    ));
    cx.update_window(f.window, |_, window, cx| {
        window.input("failed draft on A", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    let retry_id = retry_button_id(cx, &f);

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.node_id == other_node()),
    );

    // Precondition: the UI has not consumed the radio switch and Retry is still
    // painted on the frame.
    assert_eq!(device(cx, &f).node_id, node);
    assert!(button(cx, f.window, "Retry", false).visible());

    raw_click(cx, f.window, retry_id);
    settle(cx, f.window);

    assert!(f.fake.state().sent.is_empty());
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
        Some("The radio changed; action cancelled")
    );
}

/// Channel Retry must use stored secret identity rather than the stale slot.
#[gpui_kit::test]
fn r2_retry_refuses_replaced_channel(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;

    open_composer(cx, &f);
    f.fake.state().fail_call = Some((
        "send_channel_text".into(),
        FakeFailure::Rejected("test".into()),
    ));
    cx.update_window(f.window, |_, window, cx| {
        window.input("failed on Public", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    let retry_id = retry_button_id(cx, &f);

    f.fake.state().channels[0].secret = [7; 16];
    f.session.send(Command::Refresh);
    wait_channel_secret(cx, &f, &node, [7; 16]);

    // Precondition: the UI has not consumed the refresh and Retry is still
    // painted on the frame.
    assert!(button(cx, f.window, "Retry", false).visible());

    raw_click(cx, f.window, retry_id);
    settle(cx, f.window);

    assert!(
        f.fake.state().sent.is_empty(),
        "Retry sent through the replacement channel"
    );
}

#[gpui_kit::test]
fn ctrl_b_in_the_composer_leaves_the_sidebar_open(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);

    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.press("secondary-b", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_some())
            .unwrap(),
        "Ctrl+B from the composer collapsed it"
    );
    assert!(cx.update(|cx| f.ui.read(cx).sidebar_open));
}

#[gpui_kit::test]
fn ctrl_f_in_the_composer_asks_the_search_box_for_focus(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);

    in_app(cx, &f, |ui, cx| ui.toggle_sidebar(cx));
    settle(cx, f.window);
    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_none())
            .unwrap()
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.press("secondary-f", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_some())
            .unwrap()
    );
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("search").focused())
            .unwrap(),
        Some(true),
        "Ctrl+F from the composer must focus the search box"
    );
    assert!(
        !cx.update(|cx| f.ui.read(cx).focus_search),
        "the search box must clear the focus request"
    );
}

#[gpui_kit::test]
fn named_incoming_bubbles_carry_the_name_style(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);
    let node = device(cx, &f).node_id;
    let bubbles = incoming_bubble_ids(cx, &f);

    assert_eq!(
        bubbles.len(),
        3,
        "the demo channel has three incoming messages"
    );

    let senders: Vec<String> = bubbles
        .iter()
        .map(|&id| sender_of(cx, &f, &node, id).expect("demo channel messages are named"))
        .collect();

    for (&id, sender) in bubbles.iter().zip(&senders) {
        let row_id = u64::try_from(id).unwrap();

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find(("msg", row_id)).is_some()
                    && window.try_find(("named-bubble", row_id)).is_some()
            })
            .unwrap(),
            "named incoming channel bubble for {sender} must carry the named-bubble marker"
        );
        assert!(
            texts_in(cx, f.window, ("msg", row_id))
                .iter()
                .any(|t| t == sender),
            "sender label {sender:?} must be painted in bubble"
        );
    }

    assert!(senders.iter().any(|s| s == "Bob"));
    assert!(senders.iter().any(|s| s == "Alice"));
}

#[gpui_kit::test]
fn direct_message_bubbles_have_no_name_style(cx: &mut TestAppContext) {
    let f = setup(&format!("thread:contact:{}", alice().key()), cx);
    let ids = rendered_msg_ids(cx, &f);

    assert!(!ids.is_empty(), "Alice's direct thread has messages");

    for id in ids {
        let row_id = u64::try_from(id).unwrap();

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find(("named-bubble", row_id)).is_none()
            })
            .unwrap(),
            "direct message bubble {id} must not carry a named-bubble marker"
        );
    }
}

#[gpui_kit::test]
fn unnamed_and_outgoing_channel_bubbles_have_no_name_style(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);
    let node = device(cx, &f).node_id;
    let unnamed = NewMessage {
        sender: None,
        ..incoming("from nobody")
    };
    let outgoing = NewMessage {
        direction: Direction::Out,
        sender: None,
        status: DeliveryStatus::Sent,
        ..incoming("from me")
    };
    let (unnamed_id, outgoing_id) = in_app(cx, &f, |ui, cx| {
        let unnamed_id = ui.store.insert_message(&node, &unnamed).unwrap().unwrap();
        let outgoing_id = ui.store.insert_message(&node, &outgoing).unwrap().unwrap();

        ui.bump(cx);

        (unnamed_id, outgoing_id)
    });

    settle(cx, f.window);

    for id in [unnamed_id, outgoing_id] {
        let row_id = u64::try_from(id).unwrap();

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find(("msg", row_id)).is_some()
                    && window.try_find(("named-bubble", row_id)).is_none()
            })
            .unwrap(),
            "msg-{id} must render without a named-bubble marker"
        );
    }

    let named: Vec<i64> = incoming_bubble_ids(cx, &f)
        .into_iter()
        .filter(|&id| id != unnamed_id)
        .collect();

    assert_eq!(named.len(), 3);

    for id in named {
        let row_id = u64::try_from(id).unwrap();
        let sender = sender_of(cx, &f, &node, id).unwrap();

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find(("named-bubble", row_id)).is_some()
            })
            .unwrap(),
            "named channel bubble for {sender} must carry the named-bubble marker"
        );
        assert!(
            texts_in(cx, f.window, ("msg", row_id))
                .iter()
                .any(|t| t == &sender),
            "sender label {sender:?} must be painted in bubble"
        );
    }
}

#[gpui_kit::test]
fn shift_enter_adds_a_line_and_sends_nothing(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_composer(cx, &f);
    cx.update_window(f.window, |_, window, cx| {
        window.input("one", cx);
        window.press("shift-enter", cx);
        window.input("two", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(value_of(cx, f.window, "composer"), "one\ntwo");
    assert!(
        sent_channel_texts(&f.fake).is_empty(),
        "Shift+Enter must insert a newline without sending: {:?}",
        f.fake.state().sent
    );
}

#[gpui_kit::test]
fn enter_while_composing_sends_nothing(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let input = open_composer(cx, &f);

    cx.update_window(f.window, |_, window, cx| {
        input.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "nihao", Some(5..5), window, cx);
            assert!(
                state.marked_text_range(window, cx).is_some(),
                "composer must be in IME composition before Enter"
            );
        });
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        sent_channel_texts(&f.fake).is_empty(),
        "Enter during IME composition must not send: {:?}",
        f.fake.state().sent
    );
    assert_eq!(value_of(cx, f.window, "composer"), "nihao");
}

#[gpui_kit::test]
fn a_revealed_message_is_centered_among_rows_of_unequal_height(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let target = in_app(cx, &f, |ui, cx| {
        let mut target = None;

        for n in 0..40 {
            let text = if n == 20 {
                "center target".to_string()
            } else {
                format!("row {n}\n{}", "variable height\n".repeat(n % 5))
            };
            let id = ui
                .store
                .insert_message(&node, &incoming(&text))
                .unwrap()
                .unwrap();

            if n == 20 {
                target = Some(id);
            }
        }

        ui.bump(cx);

        target.unwrap()
    });
    let target_key = u64::try_from(target).unwrap();

    cx.update_window(f.window, |_, window, cx| {
        window.click("search", cx);
        window.input("center target", cx);
    })
    .unwrap();
    settle(cx, f.window);
    raw_click(cx, f.window, ("search-hit-row", target_key));
    settle(cx, f.window);

    let (viewport, row_visible, row) = cx
        .update_window(f.window, |_, window, _| {
            let row = window.find(("msg", target_key));

            (window.find("msgs").bounds(), row.visible(), row.bounds())
        })
        .unwrap();
    let error = (f32::from(viewport.center().y) - f32::from(row.center().y)).abs();

    assert!(row_visible, "the revealed message row must be visible");
    assert!(
        error < 2.,
        "reveal is not centered: error={error}, viewport={viewport:?}, row={row:?}"
    );
}

#[gpui_kit::test]
fn a_later_load_scrolls_only_when_the_newest_message_changes(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let target = in_app(cx, &f, |ui, cx| {
        let mut target = None;

        for n in 0..40 {
            let text = if n == 20 {
                "stay put target".to_string()
            } else {
                format!("row {n}\n{}", "variable height\n".repeat(n % 5))
            };
            let id = ui
                .store
                .insert_message(&node, &incoming(&text))
                .unwrap()
                .unwrap();

            if n == 20 {
                target = Some(id);
            }
        }

        ui.bump(cx);

        target.unwrap()
    });
    let target_key = u64::try_from(target).unwrap();

    cx.update_window(f.window, |_, window, cx| {
        window.click("search", cx);
        window.input("stay put target", cx);
    })
    .unwrap();
    settle(cx, f.window);
    raw_click(cx, f.window, ("search-hit-row", target_key));
    settle(cx, f.window);

    let (viewport, before_bump) = cx
        .update_window(f.window, |_, window, _| {
            (
                window.find("msgs").bounds(),
                window.find(("msg", target_key)).bounds(),
            )
        })
        .unwrap();
    let initial_error = (f32::from(viewport.center().y) - f32::from(before_bump.center().y)).abs();

    assert!(
        initial_error < 2.,
        "reveal must start centered before testing later loads: error={initial_error}"
    );

    // An unrelated reload with no new message must preserve the scroll offset.
    in_app(cx, &f, |ui, cx| ui.bump(cx));
    settle(cx, f.window);

    let after_bump = cx
        .update_window(f.window, |_, window, _| {
            window.find(("msg", target_key)).bounds()
        })
        .unwrap();
    let drift = (f32::from(after_bump.origin.y) - f32::from(before_bump.origin.y)).abs();

    assert!(
        drift < 0.5,
        "an unrelated reload must leave the scroll position alone: before={before_bump:?}, after={after_bump:?}"
    );

    // A new incoming message changes the newest id and scrolls to the bottom.
    let newest = in_app(cx, &f, |ui, cx| {
        let id = ui
            .store
            .insert_message(&node, &incoming("fresh message at the bottom"))
            .unwrap()
            .unwrap();

        ui.bump(cx);

        id
    });
    let newest_key = u64::try_from(newest).unwrap();

    settle(cx, f.window);

    let (viewport, newest_visible, newest_bounds, target_after_arrival) = cx
        .update_window(f.window, |_, window, _| {
            let newest_el = window.find(("msg", newest_key));

            (
                window.find("msgs").bounds(),
                newest_el.visible(),
                newest_el.bounds(),
                window.find(("msg", target_key)).bounds(),
            )
        })
        .unwrap();

    assert!(
        newest_visible,
        "a new message must scroll the newest row into view"
    );
    assert!(
        newest_bounds.bottom() <= viewport.bottom() + px(1.),
        "the newest row must reach the bottom of the viewport: newest={newest_bounds:?}, viewport={viewport:?}"
    );
    assert!(
        target_after_arrival.origin.y < before_bump.origin.y - px(100.),
        "scrolling to the bottom must move the earlier middle row upward"
    );
}

#[gpui_kit::test]
fn the_composer_takes_the_focus_when_a_thread_view_mounts(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);
    let focused = cx
        .update_window(f.window, |_, window, _| {
            window
                .within("composer")
                .find_all_by_role(Role::MultilineTextInput)
                .into_iter()
                .next()
                .expect("composer multiline input")
                .focused()
        })
        .unwrap();

    assert_eq!(focused, Some(true), "a mounted composer must take focus");
}

#[gpui_kit::test]
fn a_draft_does_not_cross_nodes_that_share_a_channel_secret(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_composer(cx, &f);
    cx.update_window(f.window, |_, window, cx| {
        window.input("first radio draft", cx);
    })
    .unwrap();
    settle(cx, f.window);

    f.session.send(Command::Disconnect);
    settle(cx, f.window);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    settle(cx, f.window);

    assert_eq!(device(cx, &f).node_id, other_node());
    assert_eq!(value_of(cx, f.window, "composer"), "");
}

#[gpui_kit::test]
fn a_queued_composer_focus_skips_a_newer_selection(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
        .unwrap();

    let old = cx.update(|cx| {
        f.shell
            .read(cx)
            .composer_input(cx)
            .unwrap()
            .read(cx)
            .focus_handle(cx)
    });

    cx.update_window(f.window, |_, window, cx| {
        assert!(
            !old.is_focused(window),
            "the mount request is still pending"
        );
        f.ui.update(cx, |ui, cx| ui.select(ThreadId::Channel(1), cx));
        assert!(window.simulate_next_frame(cx) > 0);
        assert!(
            !old.is_focused(window),
            "channel 0's queued callback focused the stale composer after channel 1 was selected"
        );
    })
    .unwrap();
}
