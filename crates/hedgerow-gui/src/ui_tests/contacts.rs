//! Headless UI tests for the contacts view: contact removal confirmation,
//! contact card import, stale-node races, and keyboard shortcut fencing.

use gpui_kit::{
    AppContext as _, ElementId, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Role, TestAppContext,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::model::{Contact, ContactKind};
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, button, button_in, device, in_app, other_node, raw_click, settle, setup, texts_in,
    value_of, wait_session,
};
use crate::app::{SettingsTab, View};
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
fn key_header_lines_up_with_contact_and_channel_keys(cx: &mut TestAppContext) {
    for (view, header) in [
        ("contacts", "contacts-table-head"),
        ("settings:channels", "channels-table-head"),
    ] {
        let f = setup(view, cx);
        let (row, key) = if view == "contacts" {
            let state = f.fake.state();
            let contact = &state.contacts[0];

            (
                views::keyed_id("contact-row", contact.public_key.clone()),
                contact.prefix(),
            )
        } else {
            (
                ElementId::from(("channel-row", 0usize)),
                "••••••••".to_owned(),
            )
        };

        cx.update_window(f.window, |_, window, _| {
            let texts = gpui_kit::base::test_support::texts(window);
            let left = |id: ElementId, label: &str| {
                texts
                    .iter()
                    .find(|t| t.path().contains(&id) && t.text() == label)
                    .expect("table text")
                    .bounds()
                    .left()
            };

            assert_eq!(left(header.into(), "Key"), left(row, &key), "{view}");
        })
        .unwrap();
    }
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

/// Returns `(public_key, name)` pairs ordered top-to-bottom by painted row `y`.
fn visible_contact_order(
    cx: &mut TestAppContext,
    f: &Fixture,
    contacts: &[(String, String)],
) -> Vec<String> {
    let mut positioned: Vec<(f32, String)> = cx
        .update_window(f.window, |_, window, _| {
            contacts
                .iter()
                .map(|(key, name)| {
                    let row = window.find(views::keyed_id("contact-row", key.clone()));

                    assert!(row.visible(), "contact row {name} must be visible");
                    (f32::from(row.bounds().origin.y), name.clone())
                })
                .collect()
        })
        .expect("query contact row bounds");

    positioned.sort_by(|a, b| a.0.total_cmp(&b.0));
    positioned.into_iter().map(|(_, name)| name).collect()
}

#[gpui_kit::test]
fn clicking_column_headers_sorts_contacts_and_toggles_direction(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    // Give Town Room `last_advert = 0` (never heard / oldest) so Heard/Asc
    // differs from the default Name/Asc order.
    f.fake.state().contacts[5].last_advert = 0;
    f.session.send(Command::Refresh);
    settle(cx, f.window);

    let pairs: Vec<(String, String)> = f
        .fake
        .state()
        .contacts
        .iter()
        .map(|c| (c.public_key.clone(), c.name.clone()))
        .collect();

    assert_eq!(
        visible_contact_order(cx, &f, &pairs),
        vec!["Alice", "Bob", "Carol", "Dave", "Hilltop RPT", "Town Room"],
        "default mount order must be Name ascending"
    );
    assert!(
        texts_in(cx, f.window, "contacts-table-head")
            .iter()
            .any(|t| t == "Name ↑")
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("sort-heard", cx);
    })
    .unwrap();
    settle(cx, f.window);

    let asc_order = visible_contact_order(cx, &f, &pairs);

    assert_eq!(
        asc_order,
        vec!["Town Room", "Alice", "Bob", "Carol", "Dave", "Hilltop RPT"],
        "clicking Heard once must put never-heard / oldest contacts first"
    );
    assert!(
        texts_in(cx, f.window, "contacts-table-head")
            .iter()
            .any(|t| t == "Heard ↑")
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("sort-heard", cx);
    })
    .unwrap();
    settle(cx, f.window);

    let mut expected_desc = asc_order;

    expected_desc.reverse();

    assert_eq!(
        visible_contact_order(cx, &f, &pairs),
        expected_desc,
        "clicking Heard a second time must reverse the order"
    );
    assert!(
        texts_in(cx, f.window, "contacts-table-head")
            .iter()
            .any(|t| t == "Heard ↓")
    );
}

#[gpui_kit::test]
fn clicking_contact_key_copies_full_public_key_and_escape_clears_filter(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let alice_key = f.fake.state().contacts[0].public_key.clone();
    let all_keys: Vec<String> = f
        .fake
        .state()
        .contacts
        .iter()
        .map(|c| c.public_key.clone())
        .collect();

    assert_eq!(alice_key.len(), 64);

    cx.update_window(f.window, |_, window, cx| {
        window.click(views::keyed_id("contact-key", alice_key.clone()), cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        texts_in(cx, f.window, "toast")
            .iter()
            .any(|t| t == "Copied"),
        "clicking the key prefix must show the Copied toast: {:?}",
        texts_in(cx, f.window, "toast")
    );
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(alice_key.clone()),
        "clipboard must contain Alice's full 64-hex public key"
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("contact-search", cx);
        window.input("ali", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(value_of(cx, f.window, "contact-search"), "ali");
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window
                .try_find(views::keyed_id("contact-row", alice_key.clone()))
                .is_some()
                && window
                    .try_find(views::keyed_id("contact-row", all_keys[1].clone()))
                    .is_none()
        })
        .unwrap(),
        "typing 'ali' must filter down to Alice"
    );

    cx.update_window(f.window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(value_of(cx, f.window, "contact-search"), "");
    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
    assert!(
        texts_in(cx, f.window, "pane-head")
            .iter()
            .any(|t| t == "6 contacts"),
        "Escape must restore all 6 contacts: {:?}",
        texts_in(cx, f.window, "pane-head")
    );
    assert!(
        cx.update_window(f.window, |_, window, _| {
            all_keys.iter().all(|key| {
                window
                    .try_find(views::keyed_id("contact-row", key.clone()))
                    .is_some()
            })
        })
        .unwrap(),
        "all 6 contact rows must render after Escape clears the filter"
    );
}

#[gpui_kit::test]
fn capacity_warning_shows_for_exact_limit_and_stays_hidden_when_saturated(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let original_contacts = f.fake.state().contacts.clone();

    assert_eq!(device(cx, &f).max_contacts, Some(255));
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("contacts-capacity").is_none()
        })
        .unwrap(),
        "saturated max_contacts (255) must not show a capacity badge"
    );

    // Raise the contact count to 255 while max_contacts remains saturated at 255:
    // the warning must still stay hidden because 255 is only a lower bound.
    {
        let mut st = f.fake.state();

        for idx in st.contacts.len()..255 {
            st.contacts.push(Contact {
                public_key: format!("{idx:064x}"),
                name: format!("Node {idx:03}"),
                kind: ContactKind::Chat,
                path_len: 1,
                last_advert: 1_760_000_000,
                lat: 0,
                lon: 0,
                last_modified: 0,
            });
        }
    }

    f.session.send(Command::Refresh);
    settle(cx, f.window);

    assert!(
        texts_in(cx, f.window, "pane-head")
            .iter()
            .any(|t| t == "255 contacts"),
        "header must report 255 contacts: {:?}",
        texts_in(cx, f.window, "pane-head")
    );
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("contacts-capacity").is_none()
        })
        .unwrap(),
        "saturated max_contacts (255) must stay hidden even at 255 contacts"
    );

    in_app(cx, &f, |ui, cx| {
        ui.open_settings(SettingsTab::Device, cx);
    });
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("device-contacts-capacity").is_none()
        })
        .unwrap(),
        "Device view must hide capacity badge when max_contacts is saturated (255)"
    );

    // Now set an exact known limit matching the 6 demo contacts.
    {
        let mut st = f.fake.state();

        st.contacts = original_contacts;
        st.device.max_contacts = Some(6);
    }

    f.session.send(Command::Refresh);
    settle(cx, f.window);

    in_app(cx, &f, |ui, cx| {
        ui.view = View::Contacts;
        cx.notify();
    });
    settle(cx, f.window);

    assert_eq!(
        texts_in(cx, f.window, "contacts-capacity"),
        vec!["Table full (6/6)"],
        "Contacts header must show exact Table full badge"
    );

    in_app(cx, &f, |ui, cx| {
        ui.open_settings(SettingsTab::Device, cx);
    });
    settle(cx, f.window);

    assert_eq!(
        texts_in(cx, f.window, "device-contacts-capacity"),
        vec!["Table full"],
        "Device facts must show Table full badge for exact limit"
    );
}

mod sidebar_contacts_search_settings_craft {
    use hedgerow_core::model::{DeliveryStatus, Direction, NewMessage, ThreadId};

    use super::*;
    use crate::ui_tests::main_text;

    #[gpui_kit::test]
    fn contacts_cache_skips_unrelated_message_inserts_bump(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;

        let (revs_before, misses_before, rebuilds_before) = cx.update(|cx| {
            (
                f.ui.read(cx).store_revisions(),
                views::contacts::test_cache_misses(),
                views::contacts::test_index_rebuilds(),
            )
        });

        in_app(cx, &f, |ui, cx| {
            ui.store
                .insert_message(
                    &node,
                    &NewMessage {
                        thread: ThreadId::Channel(0),
                        direction: Direction::In,
                        sender: Some("Alice".into()),
                        text: "unrelated chat traffic".into(),
                        sender_ts: 1_760_000_123,
                        received_at: 1_760_000_123,
                        path_len: None,
                        snr: None,
                        status: DeliveryStatus::Received,
                    },
                )
                .unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let (revs_after, misses_after, rebuilds_after) = cx.update(|cx| {
            (
                f.ui.read(cx).store_revisions(),
                views::contacts::test_cache_misses(),
                views::contacts::test_index_rebuilds(),
            )
        });

        assert!(
            revs_after.message_inserts > revs_before.message_inserts,
            "message_inserts revision must have advanced"
        );
        assert_eq!(
            revs_after.contacts, revs_before.contacts,
            "contacts revision must stay unchanged on message insert"
        );
        assert_eq!(
            misses_after, misses_before,
            "Contacts cache must skip recomputation on unrelated message_inserts bump"
        );
        assert_eq!(
            rebuilds_after, rebuilds_before,
            "Contacts pre-index must skip SQLite reload on unrelated message_inserts bump"
        );

        // Filtering and sorting reuse the pre-indexed snapshot without reloading SQLite.
        cx.update_window(f.window, |_, window, cx| {
            window.click("contact-search", cx);
            window.input("ali", cx);
        })
        .unwrap();
        settle(cx, f.window);

        cx.update_window(f.window, |_, window, cx| {
            window.click("sort-heard", cx);
        })
        .unwrap();
        settle(cx, f.window);

        assert!(
            views::contacts::test_cache_misses() > misses_after,
            "filter and sort changes must recompute visible order"
        );
        assert_eq!(
            views::contacts::test_index_rebuilds(),
            rebuilds_after,
            "typing search or toggling sort must not rebuild pre-indexed contacts"
        );
    }

    #[gpui_kit::test]
    fn remove_contact_emits_danger_while_apply_device_does_not(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let first_key = f.fake.state().contacts[0].public_key.clone();
        let row_id = views::keyed_id("contact-row", first_key);
        let remove = button_in(cx, f.window, row_id, "Remove");

        click_snapshot(cx, &f, &remove);
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("dialog-confirm").is_some()
                    && window.try_find("dialog-confirm-danger").is_some()
            })
            .unwrap(),
            "Remove contact confirmation must emit dialog-confirm-danger"
        );

        cx.update_window(f.window, |_, window, cx| {
            window.click("dialog-cancel", cx);
        })
        .unwrap();
        settle(cx, f.window);

        in_app(cx, &f, |ui, cx| {
            ui.open_settings(SettingsTab::Device, cx);
        });
        settle(cx, f.window);

        cx.update_window(f.window, |_, window, cx| {
            window.click("dev-power", cx);
            window.press("secondary-a", cx);
            window.press("backspace", cx);
            window.input("18", cx);
            window.render_frame(cx);
        })
        .unwrap();
        settle(cx, f.window);

        let apply = button(cx, f.window, "Apply", false);

        click_snapshot(cx, &f, &apply);
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("dialog-confirm").is_some()
                    && window.try_find("dialog-confirm-danger").is_none()
            })
            .unwrap(),
            "Apply device settings confirmation must NOT emit dialog-confirm-danger"
        );
    }

    #[gpui_kit::test]
    fn search_renders_skeleton_while_paused_and_replaces_with_hits(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("antenna".into(), cx));
        cx.run_until_parked();
        cx.update_window(f.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();

        gate.wait_captured();
        cx.update_window(f.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("search-skeleton").is_some()
                    && window.find_all("search-hit").is_empty()
            })
            .unwrap(),
            "Search must render id(\"search-skeleton\") while initial background search is paused"
        );
        assert!(
            main_text(cx, f.window).contains("Searching…"),
            "header detail must still report Searching… while loading"
        );

        gate.release();
        settle(cx, f.window);

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("search-skeleton").is_none()
                    && !window.find_all("search-hit").is_empty()
            })
            .unwrap(),
            "Search must replace skeleton with hits once background search completes"
        );
    }

    #[gpui_kit::test]
    fn sidebar_open_palette_button_opens_command_palette(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);

        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("open-palette").is_some() && window.try_find("palette").is_none()
            })
            .unwrap(),
            "open-palette button must exist in sidebar and palette must start closed"
        );

        raw_click(cx, f.window, "open-palette");
        settle(cx, f.window);

        assert!(
            cx.update(|cx| f.ui.read(cx).palette_open),
            "clicking open-palette must set ui.palette_open"
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("palette").is_some()
            })
            .unwrap(),
            "clicking open-palette must render id(\"palette\")"
        );
    }
}
