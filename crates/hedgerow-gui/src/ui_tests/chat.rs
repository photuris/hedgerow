//! Headless UI tests for the chat view and composer: opening/arrival read
//! tracking, raw Enter delivery, draft isolation across nodes and replaced
//! channels, Retry guards, keyboard shortcuts, sender bubble markers,
//! Shift+Enter newlines, and IME composition guards.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, ElementId, Entity, EntityInputHandler as _, Focusable as _, InputEvent as _,
    KeyDownEvent, KeyUpEvent, Keystroke, ListOffset, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Role, ScrollDelta, ScrollEvent, TestAppContext,
    component::input::TextareaState,
    point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::model::{Channel, DeliveryStatus, Direction, NewMessage, ThreadId};
use hedgerow_core::radio::{FakeFailure, FakeRadio, FakeSent};
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, WAIT, button, device, in_app, other_node, raw_click, raw_keys, raw_text, settle,
    setup, texts_in, value_of, wait_session,
};
use crate::app::{self, ChatTarget, View};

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

    // A new incoming message while scrolled up keeps the reading position steady
    // and announces the unseen arrival on the floating jump pill.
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

    let after_arrival = cx
        .update_window(f.window, |_, window, _| {
            window.find(("msg", target_key)).bounds()
        })
        .unwrap();
    let arrival_drift = (f32::from(after_arrival.origin.y) - f32::from(before_bump.origin.y)).abs();

    assert!(
        arrival_drift < 0.5,
        "an incoming message while scrolled up must preserve reading position: before={before_bump:?}, after={after_arrival:?}"
    );
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find("jump-latest").visible()
        })
        .unwrap(),
        "floating jump-latest pill must appear when scrolled up"
    );
    assert_eq!(
        cx.update_window(f.window, |_, window, _| {
            window.find("jump-latest").label().map(str::to_string)
        })
        .unwrap()
        .as_deref(),
        Some("1 new message ↓")
    );

    // Clicking the jump pill scrolls the newest row into view and clears the pill.
    raw_click(cx, f.window, "jump-latest");
    settle(cx, f.window);

    let (viewport, newest_visible, newest_bounds, jump_gone) = cx
        .update_window(f.window, |_, window, _| {
            let newest_el = window.find(("msg", newest_key));

            (
                window.find("msgs").bounds(),
                newest_el.visible(),
                newest_el.bounds(),
                window.try_find("jump-latest").is_none(),
            )
        })
        .unwrap();

    assert!(
        newest_visible,
        "clicking jump-latest must scroll the newest row into view"
    );
    assert!(
        newest_bounds.bottom() <= viewport.bottom() + px(1.),
        "the newest row must reach the bottom of the viewport: newest={newest_bounds:?}, viewport={viewport:?}"
    );
    assert!(
        jump_gone,
        "jump-latest pill must disappear once back at the bottom"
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

/// Dispatches a right click at the center of `id` on the already-drawn frame.
fn raw_right_click(cx: &mut TestAppContext, f: &Fixture, id: impl Into<ElementId>) {
    let id = id.into();

    cx.update_window(f.window, |_, window, cx| {
        let target = window.find(id);

        assert!(
            target.visible(),
            "raw_right_click target {:?} is not visible",
            target.path()
        );

        let position = target.bounds().center();
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Right,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Right,
                position,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("raw_right_click");
}

/// Dispatches a real vertical scroll wheel event over the `"msgs"` viewport
/// (positive `dy` scrolls up toward older messages; negative `dy` scrolls down).
fn scroll_msgs(cx: &mut TestAppContext, f: &Fixture, dy: f32) {
    cx.update_window(f.window, |_, window, cx| {
        let position = window.find("msgs").bounds().center();

        window.dispatch_event(
            ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                ..ScrollEvent::default()
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("scroll_msgs");
}

#[gpui_kit::test]
fn load_older_messages_button_appears_and_loads_older_history(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let oldest = in_app(cx, &f, |ui, cx| {
        let now = app::now_secs();
        let mut oldest = None;

        for n in 0..600 {
            let mut msg = incoming(&format!("history message {n}"));

            msg.received_at = now;

            let id = ui.store.insert_message(&node, &msg).unwrap().unwrap();

            if oldest.is_none() {
                oldest = Some(id);
            }
        }

        ui.bump(cx);

        oldest.unwrap()
    });

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);

    let list_state = cx.update(|cx| f.shell.read(cx).chat_list_state(cx).expect("mounted chat"));

    list_state.scroll_to(ListOffset {
        item_ix: 0,
        offset_in_item: px(0.),
    });
    settle(cx, f.window);

    let loaded_before = cx.update(|cx| {
        f.shell
            .read(cx)
            .chat_loaded_message_ids(cx)
            .expect("loaded ids")
    });

    assert_eq!(loaded_before.len(), 500);
    assert!(
        !loaded_before.contains(&oldest),
        "initial 500-message load must not include oldest message {oldest}"
    );
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find("load-older").visible()
        })
        .unwrap(),
        "load-older button must be visible at the top of a truncated thread"
    );

    let first_loaded_before = loaded_before[0];
    let first_loaded_key = u64::try_from(first_loaded_before).unwrap();

    raw_click(cx, f.window, "load-older");
    settle(cx, f.window);

    let loaded_after = cx.update(|cx| {
        f.shell
            .read(cx)
            .chat_loaded_message_ids(cx)
            .expect("loaded ids after pagination")
    });
    let day_labels = cx.update(|cx| f.shell.read(cx).chat_day_labels(cx).expect("day labels"));

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("load-older").is_none()
        })
        .unwrap(),
        "load-older button must disappear once all older history is loaded"
    );
    assert_eq!(loaded_after.len(), 603);
    assert!(
        loaded_after.contains(&oldest),
        "paginated thread must include oldest message {oldest}"
    );
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find(("msg", first_loaded_key)).visible()
        })
        .unwrap(),
        "pagination must keep the previously visible boundary message anchored instead of jumping to bottom"
    );
    assert_eq!(
        day_labels.iter().filter(|l| l.as_str() == "Today").count(),
        1,
        "same-day separator must appear only once across the prepend boundary: {day_labels:?}"
    );
}

#[gpui_kit::test]
fn scrolled_up_chat_preserves_anchor_past_limit_and_on_status_update(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let outgoing_id = in_app(cx, &f, |ui, cx| {
        let now = app::now_secs();
        let day_secs = 86_400_i64;

        // Insert 520 messages (> MESSAGE_LIMIT = 500), including a non-monotonic
        // sender-clock sequence [day-2, day-1, day-2] inside the loaded window
        // to exercise unique `ChatRowKey::Day { first_msg_id }` keys.
        for n in 0..520 {
            let mut msg = incoming(&format!("row {n}\n{}", "body line\n".repeat(n % 4 + 1)));

            msg.received_at = now;

            if n == 40 {
                msg.sender_ts = u32::try_from(now - 2 * day_secs + 10).unwrap();
            } else if n == 41 {
                msg.sender_ts = u32::try_from(now - day_secs + 10).unwrap();
            } else if n == 42 {
                msg.sender_ts = u32::try_from(now - 2 * day_secs + 20).unwrap();
            }

            ui.store.insert_message(&node, &msg).unwrap();
        }

        let mut outgoing = NewMessage {
            direction: Direction::Out,
            sender: None,
            status: DeliveryStatus::Sent,
            ..incoming("outgoing sent message")
        };

        outgoing.received_at = now;

        let out_id = ui.store.insert_message(&node, &outgoing).unwrap().unwrap();

        ui.bump(cx);

        out_id
    });

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("jump-latest").is_none()
        })
        .unwrap(),
        "jump-latest must be hidden when at the bottom"
    );

    // Real wheel event upward exercises `set_scroll_handler` without borrowing
    // `list_state` re-entrantly.
    scroll_msgs(cx, &f, 600.);
    settle(cx, f.window);

    // Jump to item 20 inside the 500-message window and record the visible
    // anchor bubble's id and screen y coordinate.
    let list_state = cx.update(|cx| f.shell.read(cx).chat_list_state(cx).expect("list state"));

    list_state.scroll_to(ListOffset {
        item_ix: 20,
        offset_in_item: px(0.),
    });
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find("jump-latest").visible()
        })
        .unwrap(),
        "jump-latest must appear when scrolled up"
    );
    assert_eq!(
        cx.update_window(f.window, |_, window, _| {
            window.find("jump-latest").label().map(str::to_string)
        })
        .unwrap()
        .as_deref(),
        Some("Jump to latest")
    );

    let anchor_msg_id = *rendered_msg_ids(cx, &f)
        .first()
        .expect("at least one rendered bubble around item 20");
    let anchor_key = u64::try_from(anchor_msg_id).unwrap();
    let anchor_bounds_before = cx
        .update_window(f.window, |_, window, _| {
            window.find(("msg", anchor_key)).bounds()
        })
        .unwrap();

    // In-place delivery status update (`Sent` -> `Delivered`) must NOT jump or
    // reset the scroll anchor.
    in_app(cx, &f, |ui, cx| {
        ui.store
            .set_status(outgoing_id, DeliveryStatus::Delivered, None)
            .unwrap();
        ui.bump(cx);
    });
    settle(cx, f.window);

    let anchor_after_status = cx
        .update_window(f.window, |_, window, _| {
            window.find(("msg", anchor_key)).bounds()
        })
        .unwrap();
    let status_drift =
        (f32::from(anchor_after_status.origin.y) - f32::from(anchor_bounds_before.origin.y)).abs();

    assert!(
        status_drift < 0.5,
        "delivery status update while scrolled up must preserve scroll anchor: before={anchor_bounds_before:?}, after={anchor_after_status:?}"
    );

    // Incoming message while > 500 messages exist evicts the oldest loaded row
    // from the 500-message window; anchor must STILL stay on the same message
    // and jump-latest must announce "1 new message ↓".
    let newest_id = in_app(cx, &f, |ui, cx| {
        let id = ui
            .store
            .insert_message(&node, &incoming("arrival past limit"))
            .unwrap()
            .unwrap();

        ui.bump(cx);

        id
    });
    let newest_key = u64::try_from(newest_id).unwrap();

    settle(cx, f.window);

    let anchor_after_eviction = cx
        .update_window(f.window, |_, window, _| {
            window.find(("msg", anchor_key)).bounds()
        })
        .unwrap();
    let eviction_drift = (f32::from(anchor_after_eviction.origin.y)
        - f32::from(anchor_bounds_before.origin.y))
    .abs();

    assert!(
        eviction_drift < 0.5,
        "incoming message past MESSAGE_LIMIT while scrolled up must preserve anchor: before={anchor_bounds_before:?}, after={anchor_after_eviction:?}"
    );
    assert_eq!(
        cx.update_window(f.window, |_, window, _| {
            window.find("jump-latest").label().map(str::to_string)
        })
        .unwrap()
        .as_deref(),
        Some("1 new message ↓")
    );

    // Clicking jump-latest jumps to the bottom and hides the pill.
    raw_click(cx, f.window, "jump-latest");
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find(("msg", newest_key)).visible() && window.try_find("jump-latest").is_none()
        })
        .unwrap(),
        "clicking jump-latest must reveal the newest message and hide the pill"
    );

    // Scroll up again and send an outgoing message: must always scroll to bottom.
    scroll_msgs(cx, &f, 600.);
    settle(cx, f.window);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find("jump-latest").visible()
        })
        .unwrap()
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.input("my outgoing reply", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    let last_id = cx.update(|cx| {
        *f.shell
            .read(cx)
            .chat_loaded_message_ids(cx)
            .unwrap()
            .last()
            .unwrap()
    });
    let last_key = u64::try_from(last_id).unwrap();

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find(("msg", last_key)).visible() && window.try_find("jump-latest").is_none()
        })
        .unwrap(),
        "sending an outgoing message while scrolled up must jump to the bottom and clear jump-latest"
    );
}

#[gpui_kit::test]
fn per_thread_draft_survives_same_update_switch_and_drops_stale_opening_edits(
    cx: &mut TestAppContext,
) {
    let f = setup("contacts", cx);
    let input = open_composer(cx, &f);
    // Keep a strong handle to the retiring Composer across unmount and reopen
    // so its input subscriptions stay alive and must rely on `self.active == false`
    // to reject delayed edits.
    let retired_composer = cx.update(|cx| {
        f.shell
            .read(cx)
            .chat_composer(cx)
            .expect("mounted composer")
    });
    let ch0_key = cx.update(|cx| {
        let ui = f.ui.read(cx);

        ChatTarget::of(&ui.store, ui.node.clone(), ThreadId::Channel(0)).key()
    });

    // Type a draft, switch to channel 1 in the SAME update without settling,
    // and simulate a delayed blur/IME cancellation on the retiring textarea
    // before GPUI releases the unmounted entity: `flush_draft` must both flush
    // the live text and deactivate the old composer so the retiring edit cannot
    // overwrite the saved draft.
    cx.update_window(f.window, |_, window, cx| {
        input.update(cx, |state, cx| {
            let len = state.text_length_utf16(window, cx).unwrap_or(0);

            state.replace_text_in_range(Some(0..len), "unsaved same-turn draft", window, cx);
        });
        f.ui.update(cx, |ui, cx| ui.select(ThreadId::Channel(1), cx));
        window.render_frame(cx);
        input.update(cx, |state, cx| {
            let len = state.text_length_utf16(window, cx).unwrap_or(0);

            state.replace_text_in_range(Some(0..len), "", window, cx);
        });
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(
        value_of(cx, f.window, "composer"),
        "",
        "switching to channel 1 must start with channel 1's own empty draft"
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.input("draft for channel 1", cx);
    })
    .unwrap();
    settle(cx, f.window);

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);
    assert_eq!(
        value_of(cx, f.window, "composer"),
        "unsaved same-turn draft",
        "returning to channel 0 must restore its draft"
    );

    // A stale edit arriving on the retired opening's textarea (while the
    // retired Composer is still alive) cannot overwrite either the reopened
    // textarea OR the saved `Ui::draft()` under the same key.
    raw_text(cx, f.window, &input, "stale overwrite");
    settle(cx, f.window);
    assert_eq!(
        value_of(cx, f.window, "composer"),
        "unsaved same-turn draft",
        "retired composer edits must never overwrite a newer opening's textarea"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).draft(&ch0_key)),
        "unsaved same-turn draft",
        "retired composer edits must never corrupt the saved Ui::draft()"
    );
    drop(retired_composer);

    // Sending channel 0's draft clears it permanently while keeping channel 1's draft.
    cx.update_window(f.window, |_, window, cx| {
        window.click("composer", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(1), cx));
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "composer"), "draft for channel 1");

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);
    assert_eq!(
        value_of(cx, f.window, "composer"),
        "",
        "sent draft must stay cleared after revisiting the thread"
    );

    // Replacing channel 1's secret must NOT inherit the old channel's draft.
    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(1), cx));
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "composer"), "draft for channel 1");

    {
        let mut radio = f.fake.state();

        radio.channels[1].name = "Replacement".into();
        radio.channels[1].secret = [7; 16];
    }

    f.session.send(Command::Refresh);
    settle(cx, f.window);

    assert_eq!(chat_title(cx, &f), "Replacement");
    assert_eq!(
        value_of(cx, f.window, "composer"),
        "",
        "a replacement channel in the same slot must not inherit the old channel's draft"
    );
}

#[gpui_kit::test]
fn message_context_menu_copies_and_inserts_mention(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);
    let node = device(cx, &f).node_id;
    let alice_msg = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .messages(&node, &ThreadId::Channel(0), 100)
            .unwrap()
            .into_iter()
            .find(|m| m.direction == Direction::In && m.sender.as_deref() == Some("Alice"))
            .expect("demo channel 0 has an incoming message from Alice")
    });
    let alice_key = u64::try_from(alice_msg.id).unwrap();

    raw_right_click(cx, &f, ("msg", alice_key));
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find("msg-menu").visible()
                && window.find("msg-copy").visible()
                && window.find("msg-mention").visible()
                && window.try_find("msg-retry").is_none()
        })
        .unwrap(),
        "incoming channel message menu must show Copy and Mention without Retry"
    );
    assert_eq!(
        texts_in(cx, f.window, "msg-mention"),
        vec!["Mention @Alice".to_string()]
    );

    raw_click(cx, f.window, "msg-copy");
    settle(cx, f.window);

    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));

    assert_eq!(copied.as_deref(), Some(alice_msg.text.as_str()));
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("msg-menu").is_none()
        })
        .unwrap(),
        "clicking Copy message must close msg-menu"
    );

    // Re-open menu and click Mention @Alice.
    raw_right_click(cx, &f, ("msg", alice_key));
    settle(cx, f.window);
    raw_click(cx, f.window, "msg-mention");
    settle(cx, f.window);

    assert_eq!(value_of(cx, f.window, "composer"), "@[Alice] ");
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("msg-menu").is_none()
        })
        .unwrap(),
        "clicking Mention must close msg-menu"
    );

    // Direct messages show Copy message without Mention, even when the stored
    // DM row carries a non-empty `sender` name.
    let named_dm_id = in_app(cx, &f, |ui, cx| {
        let dm = NewMessage {
            thread: alice(),
            direction: Direction::In,
            sender: Some("Alice".into()),
            text: "direct message with explicit sender".into(),
            sender_ts: fresh_ts(),
            received_at: app::now_secs(),
            path_len: None,
            snr: None,
            status: DeliveryStatus::Received,
        };
        let id = ui.store.insert_message(&node, &dm).unwrap().unwrap();

        ui.select(alice(), cx);
        ui.bump(cx);

        id
    });
    let dm_key = u64::try_from(named_dm_id).unwrap();

    settle(cx, f.window);

    raw_right_click(cx, &f, ("msg", dm_key));
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.find("msg-menu").visible()
                && window.find("msg-copy").visible()
                && window.try_find("msg-mention").is_none()
        })
        .unwrap(),
        "direct message context menu must omit Mention"
    );

    // Escape closes the context menu cleanly.
    cx.update_window(f.window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("msg-menu").is_none()
        })
        .unwrap(),
        "Escape must close msg-menu"
    );
}

#[gpui_kit::test]
fn deferred_incoming_read_and_reveal_callbacks_recheck_focus_and_channel_at_delivery(
    cx: &mut TestAppContext,
) {
    // Sub-case A: focus lost before incoming-read callback runs.
    {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;

        assert_eq!(channel_unread(cx, &f), 0);

        in_app(cx, &f, |ui, cx| {
            ui.store
                .insert_message(&node, &incoming("arrived right before blur"))
                .unwrap();
            ui.bump(cx);
        });
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        // Blur BEFORE pumping the queued next-frame callback.
        app::set_test_focus(false);
        settle(cx, f.window);

        assert_eq!(
            channel_unread(cx, &f),
            1,
            "losing focus before deferred incoming-read callback must leave channel unread"
        );
        app::set_test_focus(true);
    }

    // Sub-case B: channel slot replaced before incoming-read callback runs.
    {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;

        assert_eq!(channel_unread(cx, &f), 0);

        in_app(cx, &f, |ui, cx| {
            ui.store
                .insert_message(&node, &incoming("arrived before slot swap"))
                .unwrap();
            ui.bump(cx);
        });
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        // Replace channel 0's secret in SQLite and insert an unread message on
        // the replacement BEFORE pumping the queued incoming-read callback.
        in_app(cx, &f, |ui, _| {
            let mut channels = ui.store.channels(&node).unwrap();

            channels[0] = Channel {
                idx: 0,
                name: "Swapped".into(),
                secret: [9; 16],
            };
            ui.store.replace_channels(&node, &channels).unwrap();
            ui.store
                .insert_message(&node, &incoming("unread on replacement channel"))
                .unwrap();
        });
        settle(cx, f.window);

        assert_eq!(
            channel_unread(cx, &f),
            1,
            "replacing channel 0 before deferred incoming-read callback must leave replacement unread"
        );
    }

    // Sub-case C: reveal-center callback fires after switching away to Contacts
    // while a strong handle keeps the retired Chat entity alive so
    // `weak.upgrade()` succeeds and the delivery guard (`still_valid`) itself
    // must reject the stale view.
    {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;
        let reveal_id = in_app(cx, &f, |ui, cx| {
            let mut target = None;

            for n in 0..40 {
                let text = if n == 20 {
                    "stale reveal target".to_string()
                } else {
                    format!("row {n}\n{}", "variable height\n".repeat(n % 4 + 1))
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

        settle(cx, f.window);
        in_app(cx, &f, |ui, cx| {
            let target = ChatTarget::of(&ui.store, ui.node.clone(), ThreadId::Channel(0));

            ui.open_message(&target, reveal_id, cx);
        });
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let (retained_chat, dropped, scroll_before) = cx.update(|cx| {
            let shell = f.shell.read(cx);
            let chat = shell
                .chat_entity()
                .expect("chat must be mounted after open_message");
            let dropped = shell
                .chat_reveal_center_dropped(cx)
                .expect("mounted chat reveal_center_dropped");
            let scroll_before = chat.read(cx).list_state().logical_scroll_top();

            (chat, dropped, scroll_before)
        });

        // Switch away to Contacts BEFORE pumping the queued reveal-center
        // callback while holding `retained_chat` alive.
        in_app(cx, &f, |ui, cx| {
            ui.view = View::Contacts;
            cx.notify();
        });
        settle(cx, f.window);

        let scroll_after = cx.update(|cx| retained_chat.read(cx).list_state().logical_scroll_top());

        assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
        assert!(
            dropped.get() >= 1,
            "stale reveal-center callback must drop cleanly and increment reveal_center_dropped"
        );
        assert_eq!(
            scroll_after, scroll_before,
            "dropped reveal-center callback must not mutate the retired chat's scroll offset"
        );
        drop(retained_chat);
    }

    // Sub-case D: reveal-center callback fires after channel 0's secret is
    // replaced in SQLite while `ui.view` stays on channel 0 and Chat stays
    // alive, exercising the live `ChatTarget::of` delivery guard independently.
    {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;
        let reveal_id = in_app(cx, &f, |ui, cx| {
            let mut target = None;

            for n in 0..40 {
                let text = if n == 20 {
                    "channel swap reveal target".to_string()
                } else {
                    format!("row {n}\n{}", "variable height\n".repeat(n % 4 + 1))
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

        settle(cx, f.window);
        in_app(cx, &f, |ui, cx| {
            let target = ChatTarget::of(&ui.store, ui.node.clone(), ThreadId::Channel(0));

            ui.open_message(&target, reveal_id, cx);
        });
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let (retained_chat, dropped, scroll_before) = cx.update(|cx| {
            let shell = f.shell.read(cx);
            let chat = shell
                .chat_entity()
                .expect("chat must be mounted after open_message");
            let dropped = shell
                .chat_reveal_center_dropped(cx)
                .expect("mounted chat reveal_center_dropped");
            let scroll_before = chat.read(cx).list_state().logical_scroll_top();

            (chat, dropped, scroll_before)
        });

        // Replace channel 0's secret in SQLite without changing `ui.view` or
        // unmounting Chat BEFORE pumping the queued reveal-center callback.
        in_app(cx, &f, |ui, _| {
            let mut channels = ui.store.channels(&node).unwrap();

            channels[0] = Channel {
                idx: 0,
                name: "Swapped reveal".into(),
                secret: [11; 16],
            };
            ui.store.replace_channels(&node, &channels).unwrap();
        });
        cx.update_window(f.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();

        let scroll_after = cx.update(|cx| retained_chat.read(cx).list_state().logical_scroll_top());

        assert!(
            dropped.get() >= 1,
            "reveal-center callback must drop when live channel secret changed before delivery"
        );
        assert_eq!(
            scroll_after, scroll_before,
            "dropped reveal-center callback must not scroll after channel replacement"
        );
        drop(retained_chat);
    }
}

mod chat_craft_and_perf {
    use hedgerow_core::model::{Contact, ContactKind, NotifyMode};

    use super::*;
    use crate::format;

    #[gpui_kit::test]
    fn header_and_message_reloads_are_domain_scoped(cx: &mut TestAppContext) {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;

        assert!(
            texts_in(cx, f.window, "pane-head")
                .iter()
                .any(|t| t == "Slot 0"),
            "the Public title already identifies the kind, so the detail shows the slot"
        );

        let (hdr_before, full_before, inc_before) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.header_reloads(),
                c.full_page_reloads(),
                c.incremental_queries(),
            )
        });

        // Unrelated contact update must trigger zero header and zero message
        // reloads in an open channel thread.
        in_app(cx, &f, |ui, cx| {
            let updated = Contact {
                public_key: "b2".repeat(32),
                name: "Bob Updated".into(),
                kind: ContactKind::Chat,
                path_len: 0,
                last_advert: 1_760_000_200,
                lat: 0,
                lon: 0,
                last_modified: 999,
            };

            ui.store.upsert_contacts(&node, &[updated]).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let (hdr_after, full_after, inc_after) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.header_reloads(),
                c.full_page_reloads(),
                c.incremental_queries(),
            )
        });

        assert_eq!(
            hdr_after, hdr_before,
            "unrelated contacts update must not reload a channel header"
        );
        assert_eq!(
            full_after, full_before,
            "unrelated contacts update must not reload channel messages"
        );
        assert_eq!(
            inc_after, inc_before,
            "unrelated contacts update must not run incremental message queries"
        );

        // Open Alice's DM thread and rename her: the DM header must refresh via
        // `contacts_rev`.
        in_app(cx, &f, |ui, cx| ui.select(alice(), cx));
        settle(cx, f.window);

        assert_eq!(chat_title(cx, &f), "Alice");
        assert!(
            texts_in(cx, f.window, "pane-head")
                .iter()
                .any(|t| t == "Chat (2 hops)"),
            "DM header must display contact kind and route"
        );

        let dm_hdr_before = cx.update(|cx| {
            f.shell
                .read(cx)
                .chat_entity()
                .expect("mounted DM chat")
                .read(cx)
                .header_reloads()
        });

        in_app(cx, &f, |ui, cx| {
            let renamed = Contact {
                public_key: "a1".repeat(32),
                name: "Alice Renamed".into(),
                kind: ContactKind::Chat,
                path_len: 1,
                last_advert: 1_760_000_300,
                lat: 0,
                lon: 0,
                last_modified: 1000,
            };

            ui.store.upsert_contacts(&node, &[renamed]).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let dm_hdr_after = cx.update(|cx| {
            f.shell
                .read(cx)
                .chat_entity()
                .expect("mounted DM chat")
                .read(cx)
                .header_reloads()
        });

        assert_eq!(chat_title(cx, &f), "Alice Renamed");
        assert!(
            texts_in(cx, f.window, "pane-head")
                .iter()
                .any(|t| t == "Chat (1 hop)"),
            "DM header detail must refresh after contact update"
        );
        assert_eq!(
            dm_hdr_after,
            dm_hdr_before + 1,
            "DM header must reload exactly once after contact rename"
        );
    }

    #[gpui_kit::test]
    fn chat_cache_reuses_messages_and_header_on_switch_back_and_refreshes_when_stale(
        cx: &mut TestAppContext,
    ) {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;
        let expected_ids = cx.update(|cx| {
            f.shell
                .read(cx)
                .chat_loaded_message_ids(cx)
                .expect("channel 0 ids")
        });

        // Switch away to channel 1 and back to channel 0: both messages and
        // header must come from `Ui::chat_cache` with zero SQLite queries.
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(1), cx));
        settle(cx, f.window);
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
        settle(cx, f.window);

        let (full_reloads, inc_queries, hdr_reloads, ids_after_hit) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("remounted chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.incremental_queries(),
                c.header_reloads(),
                c.loaded_message_ids(),
            )
        });

        assert_eq!(
            full_reloads, 0,
            "switch-back must hit Ui::chat_cache with zero message page reloads"
        );
        assert_eq!(
            inc_queries, 0,
            "switch-back with unchanged revisions must run zero incremental queries"
        );
        assert_eq!(
            hdr_reloads, 0,
            "switch-back must reuse cached header with zero SQLite queries"
        );
        assert_eq!(ids_after_hit, expected_ids);
        assert_eq!(chat_title(cx, &f), "Public");

        // Switch away, insert a new message into channel 0, and switch back:
        // messages must reload fresh while the header still hits cache.
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(1), cx));
        settle(cx, f.window);

        let fresh_id = in_app(cx, &f, |ui, cx| {
            let id = ui
                .store
                .insert_message(&node, &incoming("arrived while away"))
                .unwrap()
                .unwrap();

            ui.bump(cx);

            id
        });

        settle(cx, f.window);
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
        settle(cx, f.window);

        let (stale_full_reloads, stale_hdr_reloads, fresh_ids) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("reloaded chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.header_reloads(),
                c.loaded_message_ids(),
            )
        });

        assert!(
            fresh_ids.contains(&fresh_id),
            "switch-back after arrival must display the newly arrived message"
        );
        assert_eq!(
            stale_full_reloads, 1,
            "stale chat cache entry must reload messages from SQLite"
        );
        assert_eq!(
            stale_hdr_reloads, 0,
            "channel header must still hit cache when only messages changed"
        );
    }

    #[gpui_kit::test]
    fn incremental_messages_since_handles_zero_one_and_multi_day_batch_and_promotes_cache(
        cx: &mut TestAppContext,
    ) {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;
        let last_ts = cx.update(|cx| {
            let ui = f.ui.read(cx);
            let msgs = ui
                .store
                .messages(&node, &ThreadId::Channel(0), 100)
                .unwrap();

            format::display_ts(msgs.last().expect("demo channel 0 has messages"))
        });

        let (full_before, inc_before, rows_before) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.incremental_queries(),
                c.row_count(),
            )
        });

        // 0 arrivals in THIS thread (insert into channel 1 instead).
        in_app(cx, &f, |ui, cx| {
            let other = NewMessage {
                thread: ThreadId::Channel(1),
                ..incoming("message in channel 1")
            };

            ui.store.insert_message(&node, &other).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let (full_0, inc_0, rows_0, splice_0, exact_0) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.incremental_queries(),
                c.row_count(),
                c.last_incremental_splice(),
                c.rows_match_full_rebuild(cx),
            )
        });

        assert_eq!(full_0, full_before);
        assert_eq!(inc_0, inc_before + 1);
        assert_eq!(rows_0, rows_before);
        assert_eq!(splice_0, None);
        assert!(exact_0);

        // 1 arrival in THIS thread on the same local day, clustering with Alice.
        let one_id = in_app(cx, &f, |ui, cx| {
            let msg = NewMessage {
                thread: ThreadId::Channel(0),
                direction: Direction::In,
                sender: Some("Alice".into()),
                text: "clustered same-day follow-up".into(),
                sender_ts: u32::try_from(last_ts).unwrap(),
                received_at: last_ts,
                path_len: None,
                snr: None,
                status: DeliveryStatus::Received,
            };
            let id = ui.store.insert_message(&node, &msg).unwrap().unwrap();

            ui.bump(cx);

            id
        });
        settle(cx, f.window);

        let (full_1, inc_1, rows_1, list_len_1, splice_1, exact_1) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.incremental_queries(),
                c.row_count(),
                c.list_state().item_count(),
                c.last_incremental_splice(),
                c.rows_match_full_rebuild(cx),
            )
        });

        assert_eq!(full_1, full_before);
        assert_eq!(inc_1, inc_before + 2);
        assert_eq!(splice_1, Some(1));
        assert_eq!(rows_1, rows_before + 1);
        assert_eq!(list_len_1, rows_1);
        assert!(
            exact_1,
            "1-message incremental append must match build_rows"
        );

        // 2 arrivals in one batch spanning TWO different new local days:
        // must splice exactly 4 rendered rows (2 Day + 2 Bubble).
        let day1_ts = last_ts + 86_400;
        let day2_ts = last_ts + 2 * 86_400;
        let (id_day1, id_day2) = in_app(cx, &f, |ui, cx| {
            let m1 = NewMessage {
                thread: ThreadId::Channel(0),
                direction: Direction::In,
                sender: Some("Bob".into()),
                text: "next day message".into(),
                sender_ts: u32::try_from(day1_ts).unwrap(),
                received_at: day1_ts,
                path_len: None,
                snr: None,
                status: DeliveryStatus::Received,
            };
            let m2 = NewMessage {
                thread: ThreadId::Channel(0),
                direction: Direction::In,
                sender: Some("Carol".into()),
                text: "two days later message".into(),
                sender_ts: u32::try_from(day2_ts).unwrap(),
                received_at: day2_ts,
                path_len: None,
                snr: None,
                status: DeliveryStatus::Received,
            };
            let id1 = ui.store.insert_message(&node, &m1).unwrap().unwrap();
            let id2 = ui.store.insert_message(&node, &m2).unwrap().unwrap();

            ui.bump(cx);

            (id1, id2)
        });
        settle(cx, f.window);

        let (full_2, inc_2, rows_2, list_len_2, splice_2, exact_2) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.incremental_queries(),
                c.row_count(),
                c.list_state().item_count(),
                c.last_incremental_splice(),
                c.rows_match_full_rebuild(cx),
            )
        });

        assert_eq!(full_2, full_before);
        assert_eq!(inc_2, inc_before + 3);
        assert_eq!(
            splice_2,
            Some(4),
            "2 arrivals across 2 new local days must splice exactly 4 rows (2 Day + 2 Bubble)"
        );
        assert_eq!(rows_2, rows_1 + 4);
        assert_eq!(list_len_2, rows_2);
        assert!(
            exact_2,
            "multi-day incremental append rows must be identical to a full build_rows rebuild"
        );

        // Incremental append must have promoted updated `Ui::chat_cache`, so
        // switch-away and switch-back hits cache with zero reloads.
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(1), cx));
        settle(cx, f.window);
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
        settle(cx, f.window);

        let (hit_full, hit_hdr, hit_ids) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("remounted chat");
            let c = chat.read(cx);

            (
                c.full_page_reloads(),
                c.header_reloads(),
                c.loaded_message_ids(),
            )
        });

        assert_eq!(
            hit_full, 0,
            "switch-back after incremental append must hit promoted Ui::chat_cache"
        );
        assert_eq!(hit_hdr, 0);
        assert!(hit_ids.ends_with(&[one_id, id_day1, id_day2]));
    }

    #[gpui_kit::test]
    fn bounded_window_eviction_keeps_limit_and_sets_has_older_without_full_reload(
        cx: &mut TestAppContext,
    ) {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;

        in_app(cx, &f, |ui, cx| {
            let now = app::now_secs();

            // 3 demo messages + 497 inserted = exactly 500 (MESSAGE_LIMIT).
            for n in 0..497 {
                let mut msg = incoming(&format!("fill window {n}"));

                msg.received_at = now;
                ui.store.insert_message(&node, &msg).unwrap();
            }

            ui.bump(cx);
        });

        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
        settle(cx, f.window);

        let (loaded_before, has_older_before, full_before, inc_before) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.loaded_message_ids(),
                c.has_older(),
                c.full_page_reloads(),
                c.incremental_queries(),
            )
        });

        assert_eq!(loaded_before.len(), 500);
        assert!(!has_older_before);

        let evicted = [loaded_before[0], loaded_before[1]];
        let (new1, new2) = in_app(cx, &f, |ui, cx| {
            let now = app::now_secs();
            let mut m1 = incoming("overflow arrival 1");
            let mut m2 = incoming("overflow arrival 2");

            m1.received_at = now;
            m2.received_at = now;

            let id1 = ui.store.insert_message(&node, &m1).unwrap().unwrap();
            let id2 = ui.store.insert_message(&node, &m2).unwrap().unwrap();

            ui.bump(cx);

            (id1, id2)
        });
        settle(cx, f.window);

        let (loaded_after, has_older_after, full_after, inc_after, exact_after) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (
                c.loaded_message_ids(),
                c.has_older(),
                c.full_page_reloads(),
                c.incremental_queries(),
                c.rows_match_full_rebuild(cx),
            )
        });

        assert_eq!(
            loaded_after.len(),
            500,
            "bounded eviction must keep loaded_message_ids().len() == 500"
        );
        assert!(
            !loaded_after.contains(&evicted[0]) && !loaded_after.contains(&evicted[1]),
            "the 2 oldest messages must be evicted"
        );
        assert_eq!(loaded_after[498], new1);
        assert_eq!(loaded_after[499], new2);
        assert!(has_older_after, "eviction must set has_older = true");
        assert_eq!(
            full_after, full_before,
            "bounded eviction must rebuild in memory without an extra messages_page query"
        );
        assert_eq!(inc_after, inc_before + 1);
        assert!(exact_after);
    }

    #[gpui_kit::test]
    fn same_id_retry_status_updates_immediately_and_sent_channel_rows_keep_incremental_append(
        cx: &mut TestAppContext,
    ) {
        let f = setup(&format!("thread:contact:{}", alice().key()), cx);
        let node = device(cx, &f).node_id;

        let failed_id = in_app(cx, &f, |ui, cx| {
            let msg = NewMessage {
                thread: alice(),
                direction: Direction::Out,
                sender: None,
                text: "retry me".into(),
                sender_ts: fresh_ts(),
                received_at: app::now_secs(),
                path_len: None,
                snr: None,
                status: DeliveryStatus::Failed,
            };
            let id = ui.store.insert_message(&node, &msg).unwrap().unwrap();

            ui.bump(cx);

            id
        });
        let row_id = u64::try_from(failed_id).unwrap();

        settle(cx, f.window);
        assert_eq!(texts_in(cx, f.window, ("msg-status", row_id)), vec!["!"]);

        for (next_status, expected_glyph) in [
            (DeliveryStatus::Pending, "◷"),
            (DeliveryStatus::Sent, "✓"),
            (DeliveryStatus::Delivered, "✓✓"),
        ] {
            in_app(cx, &f, |ui, cx| {
                ui.store.set_status(failed_id, next_status, None).unwrap();
                ui.bump(cx);
            });
            settle(cx, f.window);

            assert_eq!(
                texts_in(cx, f.window, ("msg-status", row_id)),
                vec![expected_glyph],
                "same-id status transition to {next_status:?} must refresh immediately"
            );
        }

        // Terminal `Sent` outgoing channel rows must NOT disable incremental appends.
        in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
        settle(cx, f.window);
        in_app(cx, &f, |ui, cx| {
            let sent_chan = NewMessage {
                thread: ThreadId::Channel(0),
                direction: Direction::Out,
                sender: None,
                text: "sent channel broadcast".into(),
                sender_ts: fresh_ts(),
                received_at: app::now_secs(),
                path_len: None,
                snr: None,
                status: DeliveryStatus::Sent,
            };

            ui.store.insert_message(&node, &sent_chan).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let (full_before, inc_before) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("channel chat");
            let c = chat.read(cx);

            (c.full_page_reloads(), c.incremental_queries())
        });

        in_app(cx, &f, |ui, cx| {
            ui.store
                .insert_message(&node, &incoming("after sent channel row"))
                .unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let (full_after, inc_after) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("channel chat");
            let c = chat.read(cx);

            (c.full_page_reloads(), c.incremental_queries())
        });

        assert_eq!(
            full_after, full_before,
            "terminal Sent channel rows must not disable incremental appends"
        );
        assert_eq!(inc_after, inc_before + 1);
    }

    #[gpui_kit::test]
    fn aria_description_hover_title_preserved_on_non_final_clustered_bubble(
        cx: &mut TestAppContext,
    ) {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;
        let base_ts = app::now_secs();
        let (m1_id, m2_id) = in_app(cx, &f, |ui, cx| {
            let m1 = NewMessage {
                thread: ThreadId::Channel(0),
                direction: Direction::In,
                sender: Some("ClusterSender".into()),
                text: "first in cluster".into(),
                sender_ts: u32::try_from(base_ts).unwrap(),
                received_at: base_ts,
                path_len: Some(2),
                snr: Some(7.5),
                status: DeliveryStatus::Received,
            };
            let m2 = NewMessage {
                thread: ThreadId::Channel(0),
                direction: Direction::In,
                sender: Some("ClusterSender".into()),
                text: "second in cluster".into(),
                sender_ts: u32::try_from(base_ts + 10).unwrap(),
                received_at: base_ts + 10,
                path_len: Some(2),
                snr: Some(7.5),
                status: DeliveryStatus::Received,
            };
            let id1 = ui.store.insert_message(&node, &m1).unwrap().unwrap();
            let id2 = ui.store.insert_message(&node, &m2).unwrap().unwrap();

            ui.bump(cx);

            (id1, id2)
        });
        settle(cx, f.window);

        let (flags1, flags2, stored_m1) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);
            let stored = f.ui.read(cx).store.message(&node, m1_id).unwrap().unwrap();

            (c.cluster_flags(m1_id), c.cluster_flags(m2_id), stored)
        });

        assert_eq!(
            flags1,
            Some((true, false)),
            "first clustered message must be non-final (cluster_start=true, cluster_end=false)"
        );
        assert_eq!(flags2, Some((false, true)));

        let m1_key = u64::try_from(m1_id).unwrap();
        let expected_hover = format::hover_title(&stored_m1);
        let actual_desc = cx
            .update_window(f.window, |_, window, _| {
                window
                    .find(("bubble", m1_key))
                    .description()
                    .map(str::to_string)
            })
            .unwrap();

        assert_eq!(
            actual_desc.as_deref(),
            Some(expected_hover.as_str()),
            "non-final clustered bubble must preserve full aria_description hover metadata"
        );
    }

    #[gpui_kit::test]
    fn chat_toggle_mute_toggles_channel_and_dm_notify_mode(cx: &mut TestAppContext) {
        let f = setup("thread:channel:0", cx);
        let node = device(cx, &f).node_id;

        assert_eq!(
            cx.update(|cx| f
                .ui
                .read(cx)
                .store
                .notify_mode(&node, &ThreadId::Channel(0))
                .unwrap()),
            NotifyMode::Default
        );
        assert_eq!(
            cx.update_window(f.window, |_, window, _| {
                window.find("chat-toggle-mute").label().map(str::to_string)
            })
            .unwrap()
            .as_deref(),
            Some("Mute conversation")
        );

        raw_click(cx, f.window, "chat-toggle-mute");
        settle(cx, f.window);

        assert_eq!(
            cx.update(|cx| f
                .ui
                .read(cx)
                .store
                .notify_mode(&node, &ThreadId::Channel(0))
                .unwrap()),
            NotifyMode::Mute
        );
        assert_eq!(
            cx.update_window(f.window, |_, window, _| {
                window.find("chat-toggle-mute").label().map(str::to_string)
            })
            .unwrap()
            .as_deref(),
            Some("Unmute conversation")
        );

        raw_click(cx, f.window, "chat-toggle-mute");
        settle(cx, f.window);

        assert_eq!(
            cx.update(|cx| f
                .ui
                .read(cx)
                .store
                .notify_mode(&node, &ThreadId::Channel(0))
                .unwrap()),
            NotifyMode::Default
        );

        // Toggle mute on a direct-message thread as well.
        in_app(cx, &f, |ui, cx| ui.select(alice(), cx));
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).store.notify_mode(&node, &alice()).unwrap()),
            NotifyMode::Default
        );

        raw_click(cx, f.window, "chat-toggle-mute");
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).store.notify_mode(&node, &alice()).unwrap()),
            NotifyMode::Mute
        );

        raw_click(cx, f.window, "chat-toggle-mute");
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).store.notify_mode(&node, &alice()).unwrap()),
            NotifyMode::Default
        );
    }

    #[gpui_kit::test]
    fn deferred_scroll_check_drops_cleanly_after_chat_unmounts(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;

        in_app(cx, &f, |ui, cx| {
            for n in 0..40 {
                ui.store
                    .insert_message(&node, &incoming(&format!("scroll row {n}")))
                    .unwrap();
            }

            ui.select(ThreadId::Channel(0), cx);
            ui.bump(cx);
        });
        settle(cx, f.window);

        // Clone only the Rc counters so no strong `Entity<Chat>` keeps Chat alive.
        let (dropped, ran) = cx.update(|cx| {
            let chat = f.shell.read(cx).chat_entity().expect("mounted chat");
            let c = chat.read(cx);

            (c.scroll_check_dropped(), c.scroll_check_ran())
        });
        let ran_before = ran.get();

        // Dispatch a wheel scroll event (queuing `window.defer`) and unmount
        // `Chat` inside the same window update before deferred effects flush.
        cx.update_window(f.window, |_, window, cx| {
            let position = window.find("msgs").bounds().center();

            window.dispatch_event(
                ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(0.), px(400.))),
                    ..ScrollEvent::default()
                }
                .to_platform_input(),
                cx,
            );
            f.ui.update(cx, |ui, cx| {
                ui.view = View::Contacts;
                cx.notify();
            });
            window.render_frame(cx);
        })
        .expect("dispatch scroll and unmount chat");
        settle(cx, f.window);

        assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
        assert!(
            dropped.get() >= 1,
            "deferred scroll check must drop cleanly after Chat unmounts (dropped={}, ran={})",
            dropped.get(),
            ran.get()
        );
        assert_eq!(
            ran.get(),
            ran_before,
            "deferred scroll check must not act after Chat unmounts"
        );
    }
}
