//! Headless UI tests for the contacts view: contact removal confirmation,
//! contact card import, stale-node races, and keyboard shortcut fencing.

use gpui_kit::{
    AppContext as _, ElementId, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Role, TestAppContext,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, button, button_in, device, other_node, raw_click, settle, setup, texts_in,
    wait_session,
};
use crate::app::View;
use crate::views;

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

/// Clicks the snapshot's center through raw pointer events and settles.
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

#[gpui_kit::test]
fn pending_contact_remove_does_not_cross_connections(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let first_key = f.fake.state().contacts[0].public_key.clone();
    let row_id = views::keyed_id("contact-row", first_key);
    let remove = button_in(cx, f.window, row_id, "Remove");

    click_snapshot(cx, &f, &remove);
    assert!(dialog_has_button(cx, &f, "Remove"));

    f.session.send(Command::Disconnect);
    settle(cx, f.window);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    settle(cx, f.window);

    assert!(
        !dialog_has_button(cx, &f, "Remove"),
        "the dialog must not outlive its radio"
    );
    assert!(
        !f.fake
            .state()
            .calls
            .iter()
            .any(|c| c.starts_with("remove_contact")),
        "{:?}",
        f.fake.state().calls
    );
}

#[gpui_kit::test]
fn import_does_not_cross_nodes(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let open = button(cx, f.window, "Import…", false);

    click_snapshot(cx, &f, &open);

    // A minimal contact card: type 2, a 32-byte key, and a name.
    let card = format!("meshcore://02{}{}", "77".repeat(32), "526576696577");

    cx.update_window(f.window, |_, window, cx| {
        window.click("import-uri", cx);
        window.input(&card, cx);
    })
    .unwrap();
    settle(cx, f.window);

    f.session.send(Command::Disconnect);
    settle(cx, f.window);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    settle(cx, f.window);
    assert_eq!(device(cx, &f).node_id, other_node());

    if dialog_has_button(cx, &f, "Import") {
        let confirm = button(cx, f.window, "Import", true);

        click_snapshot(cx, &f, &confirm);
    }

    assert!(
        !f.fake.state().calls.iter().any(|c| c == "import_contact"),
        "an import opened for the first radio reached the second: {:?}",
        f.fake.state().calls
    );
}

/// A stale Remove control must not create a confirmation bound to B.
#[gpui_kit::test]
fn r2_contact_remove_opening_uses_displayed_node(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let alice = f.fake.state().contacts[0].public_key.clone();
    let row_id = views::keyed_id("contact-row", alice.clone());
    let remove = button_in(cx, f.window, row_id.clone(), "Remove");

    assert!(remove.visible());

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    f.fake.state().device.node_id = other_node();
    f.fake.state().contacts[0].name = "B's Alice".into();
    f.session.send(Command::Connect);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.node_id == other_node()),
    );

    // Consume the actor state without rendering new rows: the stale button is
    // still painted, and the click dispatches onto it raw.
    let next_state = f.session.state();

    cx.update_window(f.window, |_, window, cx| {
        let stale_row_texts = super::texts_in_window(window, &row_id);

        assert!(
            stale_row_texts.iter().any(|t| t == "Alice"),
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
        f.fake
            .state()
            .contacts
            .iter()
            .any(|c| c.public_key == alice),
        "a Remove drawn for A deleted B's contact: {:?}",
        f.fake.state().calls
    );
}

/// Import's actor guard must also work before the pending observer can close it.
#[gpui_kit::test]
fn r2_import_refuses_actor_node_change_before_ui_update(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let open = button(cx, f.window, "Import…", false);

    click_snapshot(cx, &f, &open);

    let card = format!("meshcore://02{}{}", "77".repeat(32), "526576696577");

    cx.update_window(f.window, |_, window, cx| {
        window.click("import-uri", cx);
        window.input(&card, cx);
    })
    .unwrap();
    settle(cx, f.window);

    let import = button(cx, f.window, "Import", true);

    assert!(import.visible());

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.node_id == other_node()),
    );

    assert_eq!(device(cx, &f).node_id, node);
    assert!(
        dialog_has_button(cx, &f, "Import"),
        "Import button must still be painted before raw dispatch"
    );

    raw_click(cx, f.window, "import-confirm");
    settle(cx, f.window);

    assert!(!f.fake.state().calls.iter().any(|c| c == "import_contact"));
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
        Some("The radio changed; action cancelled")
    );
}

#[gpui_kit::test]
fn ctrl_b_on_a_main_pane_button_leaves_the_sidebar_open(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    cx.update_window(f.window, |_, window, cx| {
        window.click("contact-search", cx);

        let mut reached = false;

        for _ in 0..20 {
            window.press("tab", cx);

            if window.find("contact-refresh").focused() == Some(true) {
                reached = true;
                break;
            }
        }

        assert!(
            reached,
            "Tab traversal from contact-search must reach contact-refresh"
        );
        assert_eq!(window.find("contact-refresh").focused(), Some(true));
        window.press("secondary-b", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_some())
            .unwrap(),
        "sidebar must stay drawn when secondary-b is pressed on a main-pane button"
    );
    assert!(cx.update(|cx| f.ui.read(cx).sidebar_open));
}

#[gpui_kit::test]
fn shortcuts_do_nothing_under_a_dialog(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let open = button(cx, f.window, "Import…", false);

    click_snapshot(cx, &f, &open);

    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("import-uri").focused())
            .unwrap(),
        Some(true),
        "import-uri must have keyboard focus when the import dialog opens"
    );

    cx.update_window(f.window, |_, window, cx| {
        window.press("secondary-b", cx);
        window.press("secondary-f", cx);
        window.press("secondary-,", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_some())
            .unwrap(),
        "sidebar must stay drawn under an open dialog"
    );
    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("layer-import").is_some() && window.try_find("dialog").is_some()
        })
        .unwrap(),
        "the import dialog must remain open"
    );
    assert_ne!(
        cx.update_window(f.window, |_, window, _| window.find("search").focused())
            .unwrap(),
        Some(true),
        "the sidebar search box must not steal focus under an open dialog"
    );

    // Repeat with the sidebar collapsed so a leaked FocusSearch shortcut cannot
    // hide behind an already-open sidebar.
    cx.update_window(f.window, |_, window, cx| {
        window.click("import-cancel", cx);
    })
    .unwrap();
    settle(cx, f.window);

    cx.update_window(f.window, |_, window, cx| {
        window.click("hide-sidebar", cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_none())
            .unwrap(),
        "sidebar must be collapsed before reopening the import dialog"
    );

    let open = button(cx, f.window, "Import…", false);

    click_snapshot(cx, &f, &open);
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("import-uri").focused())
            .unwrap(),
        Some(true),
        "import-uri must have keyboard focus when the import dialog reopens"
    );

    cx.update_window(f.window, |_, window, cx| {
        window.press("secondary-f", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("layer-import").is_some()
        })
        .unwrap(),
        "the import dialog layer must remain drawn"
    );
    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_none())
            .unwrap(),
        "secondary-f must not open a collapsed sidebar under a dialog"
    );
}
