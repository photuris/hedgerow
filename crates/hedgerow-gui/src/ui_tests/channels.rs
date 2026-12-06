//! Headless UI tests for the settings Channels tab: adding and removing
//! channels, modal dismissal via Escape/backdrop/Enter, cross-connection and
//! stale-slot removal guards, and add-channel draft isolation across nodes.

use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, ElementId, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Role, TestAppContext, point, px,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, WAIT, button, button_in, device, has_text, other_node, page, raw_click, settle, setup,
    texts_in, texts_in_window, value_of, wait_session,
};

/// Whether a dialog currently renders a button labelled `label`.
fn dialog_has_button(cx: &mut TestAppContext, f: &Fixture, label: &str) -> bool {
    let dialog_id = ElementId::from("dialog");

    cx.update_window(f.window, |_, window, _| {
        window
            .find_all_by_role(Role::Button)
            .into_iter()
            .any(|el| el.label() == Some(label) && el.path().contains(&dialog_id))
    })
    .expect("query dialog buttons")
}

/// Clicks `snap`'s center through raw pointer events and settles.
fn click_snapshot(cx: &mut TestAppContext, f: &Fixture, snap: &ElementSnapshot) {
    assert!(snap.visible(), "target {:?} is not visible", snap.path());

    let pos = snap.bounds().center();

    cx.update_window(f.window, |_, window, cx| {
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position: pos,
                pressed_button: None,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("click_snapshot");
    settle(cx, f.window);
}

/// Replaces the entire text of single-line input `id` with `text` and renders
/// a frame.
fn replace_input(cx: &mut TestAppContext, f: &Fixture, id: &'static str, text: &str) {
    cx.update_window(f.window, |_, window, cx| {
        window.click(id, cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);

        if !text.is_empty() {
            window.input(text, cx);
        }

        window.render_frame(cx);
    })
    .expect("replace_input");
}

/// Opens the `Select` with id `id`, steps down `steps_down` options, confirms
/// with Enter, settles, and checks that the accessibility value became
/// `expected`.
fn choose_select(
    cx: &mut TestAppContext,
    f: &Fixture,
    id: &'static str,
    steps_down: usize,
    expected: &str,
) {
    cx.update_window(f.window, |_, window, cx| {
        window.within(id).click("input", cx);

        for _ in 0..steps_down {
            window.press("down", cx);
        }

        window.press("enter", cx);
    })
    .expect("choose_select");
    settle(cx, f.window);

    assert_eq!(
        value_of(cx, f.window, id),
        expected,
        "select {id} did not commit {expected:?}"
    );
}

#[gpui_kit::test]
fn channel_commands_and_modal_close(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);

    replace_input(cx, &f, "new-name", "smoke");

    let add = button(cx, f.window, "Add", false);

    click_snapshot(cx, &f, &add);

    let added = f
        .fake
        .state()
        .channels
        .iter()
        .find(|c| c.name == "#smoke")
        .cloned()
        .unwrap();

    assert_eq!(added.idx, 3);
    assert_eq!(
        added.secret,
        hedgerow_core::text::hashtag_secret("#smoke").unwrap()
    );

    let row_id = ("channel-row", usize::from(added.idx));
    let question = "Remove channel #smoke from slot 3?";
    let remove = button_in(cx, f.window, row_id, "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(page(cx, f.window).join("\n").contains(question));

    cx.update_window(f.window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert!(
        !page(cx, f.window).join("\n").contains(question),
        "Escape closes the dialog"
    );

    let remove = button_in(cx, f.window, row_id, "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(page(cx, f.window).join("\n").contains(question));

    // Click the backdrop outside the centered dialog card.
    cx.update_window(f.window, |_, window, cx| {
        let overlay = window.find("overlay");
        let dialog = window.find("dialog");
        let pos = overlay.bounds().origin + point(px(10.), px(10.));

        assert!(
            !dialog.bounds().contains(&pos),
            "backdrop click landed inside dialog card"
        );

        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position: pos,
                pressed_button: None,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    settle(cx, f.window);
    assert!(
        !page(cx, f.window).join("\n").contains(question),
        "the backdrop closes the dialog"
    );

    let remove = button_in(cx, f.window, row_id, "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(page(cx, f.window).join("\n").contains(question));

    cx.update_window(f.window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        !f.fake.state().channels.iter().any(|c| c.name == "#smoke"),
        "Enter confirms the removal"
    );
    assert!(
        f.fake.state().calls.iter().any(|c| c == "clear_channel:3"),
        "{:?}",
        f.fake.state().calls
    );
}

#[gpui_kit::test]
fn pending_channel_remove_does_not_cross_connections(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);
    let remove = button_in(cx, f.window, ("channel-row", 0usize), "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(has_text(cx, f.window, "Remove channel Public from slot 0?"));

    f.session.send(Command::Disconnect);
    settle(cx, f.window);

    {
        let mut radio = f.fake.state();

        radio.device.node_id = other_node();
        radio.device.name = "Other radio".into();
        radio.channels[0].name = "Other channel".into();
    }

    f.session.send(Command::Connect);
    settle(cx, f.window);
    assert!(cx.update(
        |cx| matches!(&f.ui.read(cx).state, ConnState::Connected(d) if d.name == "Other radio")
    ));

    if dialog_has_button(cx, &f, "Remove") {
        let confirm = button(cx, f.window, "Remove", true);

        click_snapshot(cx, &f, &confirm);
    }

    assert!(
        f.fake.state().channels.iter().any(|c| c.idx == 0),
        "the confirmation for Public must not clear Other channel on another node"
    );
}

#[gpui_kit::test]
fn channel_remove_is_refused_when_the_slot_changed(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);
    let remove = button_in(cx, f.window, ("channel-row", 0usize), "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(dialog_has_button(cx, &f, "Remove"));

    // Same node, same slot, different channel: the question no longer applies.
    f.fake.state().channels[0].secret = [7; 16];
    f.session.send(Command::Refresh);
    settle(cx, f.window);

    if dialog_has_button(cx, &f, "Remove") {
        let confirm = button(cx, f.window, "Remove", true);

        click_snapshot(cx, &f, &confirm);
    }

    assert!(
        f.fake.state().channels.iter().any(|c| c.idx == 0),
        "slot 0 now holds another channel and must not be cleared"
    );
}

#[gpui_kit::test]
fn confirmation_rechecks_session_before_ui_consumes_updates(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);
    let remove = button_in(cx, f.window, ("channel-row", 0usize), "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(dialog_has_button(cx, &f, "Remove"));

    let original_node = device(cx, &f).node_id;

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);

    {
        let mut radio = f.fake.state();

        radio.device.node_id = other_node();
        radio.channels[0].secret = [7; 16];
        radio.channels[0].name = "Other channel".into();
    }

    f.session.send(Command::Connect);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.node_id == other_node()),
    );

    // The session has switched radios; the UI's update task has not run yet.
    assert_eq!(device(cx, &f).node_id, original_node);
    assert!(
        dialog_has_button(cx, &f, "Remove"),
        "Remove confirm button must still be painted before raw dispatch"
    );

    raw_click(cx, f.window, "dialog-confirm");
    settle(cx, f.window);

    assert!(
        f.fake.state().channels.iter().any(|c| c.idx == 0),
        "an old confirmation cleared a channel on another radio: {:?}",
        f.fake.state().calls
    );
}

/// A channel form filled on A must not write to B after reconnect.
#[gpui_kit::test]
fn r2_add_channel_draft_does_not_cross_nodes(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);

    choose_select(cx, &f, "new-kind", 1, "Private");
    replace_input(cx, &f, "new-name", "Private for A");
    replace_input(cx, &f, "new-key", &"42".repeat(16));
    settle(cx, f.window);

    f.session.send(Command::Disconnect);
    settle(cx, f.window);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    settle(cx, f.window);

    assert_eq!(device(cx, &f).node_id, other_node());
    assert_eq!(
        value_of(cx, f.window, "new-name"),
        "",
        "the draft prepared for A survived onto B"
    );

    let add = button(cx, f.window, "Add", false);

    click_snapshot(cx, &f, &add);
    assert!(
        !f.fake
            .state()
            .calls
            .iter()
            .any(|c| c.starts_with("set_channel")),
        "channel credentials prepared for A were installed on B: {:?}",
        f.fake.state().calls
    );
}

/// A local stale-slot refusal must explain why Remove did nothing.
#[gpui_kit::test]
fn r2_channel_remove_refusal_is_visible(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);
    let remove = button_in(cx, f.window, ("channel-row", 0usize), "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(dialog_has_button(cx, &f, "Remove"));

    let node = device(cx, &f).node_id;

    f.fake.state().channels[0].secret = [7; 16];
    f.session.send(Command::Refresh);

    let deadline = Instant::now() + WAIT;

    loop {
        let updated = cx.update(|cx| {
            f.ui.read(cx)
                .store
                .channels(&node)
                .unwrap()
                .iter()
                .any(|c| c.idx == 0 && c.secret == [7; 16])
        });

        if updated {
            break;
        }

        assert!(Instant::now() < deadline, "store did not refresh slot 0");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(cx.update(|cx| {
        f.ui.read(cx)
            .store
            .channels(&node)
            .unwrap()
            .iter()
            .any(|c| c.idx == 0 && c.secret == [7; 16])
    }));

    raw_click(cx, f.window, "dialog-confirm");
    settle(cx, f.window);

    assert!(
        !f.fake
            .state()
            .calls
            .iter()
            .any(|c| c.starts_with("clear_channel"))
    );
    assert!(!dialog_has_button(cx, &f, "Remove"));
    assert!(
        cx.update(|cx| f.ui.read(cx).toast.is_some()),
        "stale-slot Remove closed with no cancellation notice"
    );
    assert!(
        texts_in(cx, f.window, "toast")
            .iter()
            .any(|t| t == "The radio changed; action cancelled"),
        "expected cancellation toast: {:?}",
        texts_in(cx, f.window, "toast")
    );
}

/// A stale channel-row Remove must retain the node it was drawn for.
#[gpui_kit::test]
fn r2_channel_remove_opening_uses_displayed_node(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);
    let row_id = ElementId::from(("channel-row", 0usize));
    let remove = button_in(cx, f.window, row_id.clone(), "Remove");

    assert!(remove.visible());

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    f.fake.state().device.node_id = other_node();
    f.fake.state().channels[0].name = "B's Public".into();
    f.session.send(Command::Connect);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.node_id == other_node()),
    );

    // Consume the actor state without rendering new rows: the stale button is
    // still painted, and the click dispatches onto it raw.
    let next_state = f.session.state();

    cx.update_window(f.window, |_, window, cx| {
        let stale_row_texts = texts_in_window(window, &row_id);

        assert!(
            stale_row_texts.iter().any(|t| t == "Public"),
            "stale row must still be painted before raw dispatch: {stale_row_texts:?}"
        );

        f.ui.update(cx, |ui, cx| ui.apply_state(next_state, cx));

        let pos = remove.bounds().center();
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position: pos,
                pressed_button: None,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
        // Render the synchronous click result before `settle` drains earlier
        // disconnect updates that are still queued in the broadcast channel.
        window.render_frame(cx);
    })
    .unwrap();

    assert!(
        texts_in(cx, f.window, "toast")
            .iter()
            .any(|t| t == "The radio changed; action cancelled"),
        "stale Remove click must paint the cancellation toast: {:?}",
        texts_in(cx, f.window, "toast")
    );

    if dialog_has_button(cx, &f, "Remove") {
        let confirm = button(cx, f.window, "Remove", true);

        click_snapshot(cx, &f, &confirm);
    }

    settle(cx, f.window);

    assert!(
        f.fake.state().channels.iter().any(|c| c.idx == 0),
        "a Remove drawn for A deleted B's Public channel: {:?}",
        f.fake.state().calls
    );
}

/// A slot occupied by an earlier queued actor command must survive Add.
#[gpui_kit::test]
fn add_refuses_a_slot_claimed_before_delivery(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);

    replace_input(cx, &f, "new-name", "late-add");
    settle(cx, f.window);

    let occupant = hedgerow_core::model::Channel {
        idx: 3,
        name: "Earlier occupant".into(),
        secret: [99; 16],
    };
    // Hold the fake while queuing both commands, so the earlier write cannot
    // update the store before the form chooses its empty slot.
    let locked = f.fake.state();

    assert!(!locked.channels.iter().any(|c| c.idx == 3));
    f.session.send(Command::SetChannel(occupant.clone()));
    raw_click(cx, f.window, "channel-add");
    drop(locked);
    settle(cx, f.window);

    assert_eq!(
        f.fake.state().channels.iter().find(|c| c.idx == 3),
        Some(&occupant),
        "Add overwrote a slot claimed by a command queued before it"
    );
    assert_eq!(
        f.fake
            .state()
            .calls
            .iter()
            .filter(|c| *c == "set_channel:3")
            .count(),
        1
    );
}

/// Leaving and reopening Channels starts a fresh form, on the same node too.
#[gpui_kit::test]
fn reopening_channels_starts_a_fresh_form(cx: &mut TestAppContext) {
    let f = setup("settings:channels", cx);

    choose_select(cx, &f, "new-kind", 1, "Private");
    replace_input(cx, &f, "new-name", "Unfinished private");
    replace_input(cx, &f, "new-key", "invalid");

    let add = button(cx, f.window, "Add", false);

    click_snapshot(cx, &f, &add);
    assert!(has_text(cx, f.window, "The key must be 32 hex characters"));

    cx.update_window(f.window, |_, w, cx| {
        w.click(crate::views::keyed_id("settings-tab", "Device"), cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert!(has_text(cx, f.window, "TX power"));

    cx.update_window(f.window, |_, w, cx| {
        w.click(crate::views::keyed_id("settings-tab", "Channels"), cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(
        value_of(cx, f.window, "new-name"),
        "",
        "an earlier opening's name survived"
    );
    assert_eq!(value_of(cx, f.window, "new-kind"), "Hashtag");
    assert!(!has_text(cx, f.window, "The key must be 32 hex characters"));

    choose_select(cx, &f, "new-kind", 1, "Private");
    assert_eq!(value_of(cx, f.window, "new-key"), "");
}

mod sidebar_contacts_search_settings_craft {
    use super::*;

    #[gpui_kit::test]
    fn remove_channel_confirmation_emits_dialog_confirm_danger(cx: &mut TestAppContext) {
        let f = setup("settings:channels", cx);
        let remove = button_in(cx, f.window, ("channel-row", 0usize), "Remove");

        click_snapshot(cx, &f, &remove);

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("dialog-confirm").is_some()
                    && window.try_find("dialog-confirm-danger").is_some()
            })
            .unwrap(),
            "Remove channel confirmation must emit dialog-confirm-danger"
        );
    }
}
