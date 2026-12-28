//! Headless UI tests for the settings view: connection draft validation and
//! saving, device form editing and revert, confirmation lifecycle across
//! device updates and disconnects, stale-state guards, and shortcut fencing.

use gpui_kit::{
    AppContext as _, ElementId, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Role, TestAppContext,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, button, device, has_text, in_app, other_node, page, raw_click, settle, setup,
    value_of, wait_session,
};
use crate::app::{SettingsTab, View};

/// The warning shown in the device confirmation dialog when radio parameters
/// change.
const RADIO_WARNING: &str = "Radios only hear each other with identical frequency, bandwidth, spreading factor, and coding rate.";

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

/// Clicks transport radio option `ix` (`0` = Bluetooth, `1` = USB serial,
/// `2` = TCP) and settles.
fn pick_transport(cx: &mut TestAppContext, f: &Fixture, ix: usize) {
    cx.update_window(f.window, |_, window, cx| {
        window.within("transport").click(ix, cx);
    })
    .expect("pick_transport");
    settle(cx, f.window);
}

#[gpui_kit::test]
fn device_confirm_builds_all_settings_and_revert(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");
    replace_input(cx, &f, "dev-freq", "915.125");
    choose_select(cx, &f, "dev-bw", 1, "125 kHz");
    choose_select(cx, &f, "dev-sf", 2, "9");
    choose_select(cx, &f, "dev-cr", 1, "4/6");
    choose_select(cx, &f, "dev-loc", 2, "Share (preferences)");
    replace_input(cx, &f, "dev-name", "New node");

    cx.update_window(f.window, |_, window, cx| {
        window.click("dev-manual-add", cx);
        window.click("dev-multi-acks", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);

    let shown = page(cx, f.window).join("\n");

    assert!(shown.contains("TX power: 20 dBm → 18 dBm"), "{shown}");
    assert!(shown.contains("Frequency: 910.525 MHz → 915.125 MHz"));
    assert!(shown.contains("Bandwidth: 62.5 kHz → 125 kHz"));
    assert!(shown.contains(RADIO_WARNING));
    assert!(
        f.fake.state().frames.is_empty(),
        "Apply must not send before confirming"
    );

    let confirm = button(cx, f.window, "Apply", true);

    click_snapshot(cx, &f, &confirm);

    let d = f.fake.state().device.clone();

    assert_eq!(
        (
            d.tx_power,
            d.radio_freq,
            d.radio_bw,
            d.sf,
            d.cr,
            d.adv_loc_policy
        ),
        (18, 915_125, 125_000, 9, 6, 2)
    );
    assert_eq!(d.name, "New node");
    assert!(d.manual_add_contacts);
    assert_eq!(d.multi_acks, 1);
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));

    replace_input(cx, &f, "dev-power", "17");

    let revert = button(cx, f.window, "Revert", false);

    click_snapshot(cx, &f, &revert);

    assert_eq!(value_of(cx, f.window, "dev-power"), "18");
}

#[gpui_kit::test]
fn clean_form_reinitializes_and_dirty_form_is_preserved(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);
    let mut report = device(cx, &f);

    report.tx_power = 19;
    in_app(cx, &f, |ui, cx| {
        ui.apply_state(ConnState::Connected(report.clone()), cx);
    });
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-power"), "19");

    replace_input(cx, &f, "dev-power", "17");
    report.tx_power = 18;
    in_app(cx, &f, |ui, cx| {
        ui.apply_state(ConnState::Connected(report), cx);
    });
    settle(cx, f.window);

    assert_eq!(value_of(cx, f.window, "dev-power"), "17");
}

#[gpui_kit::test]
fn confirmation_diff_stays_valid_when_device_changes(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);
    assert!(
        dialog_has_button(cx, &f, "Apply"),
        "the TX power confirmation is open"
    );

    // The radio changes frequency behind the open dialog.
    f.fake.state().device.radio_freq = 915_000;
    f.session.send(Command::Refresh);
    settle(cx, f.window);
    assert_eq!(device(cx, &f).radio_freq, 915_000);

    // The dialog lists only TX power: it must not stay open to send a frequency.
    if dialog_has_button(cx, &f, "Apply") {
        let confirm = button(cx, f.window, "Apply", true);

        click_snapshot(cx, &f, &confirm);
    }

    assert_eq!(
        f.fake.state().device.radio_freq,
        915_000,
        "a confirmation that lists only TX power must not reset a newer frequency"
    );
}

#[gpui_kit::test]
fn confirmation_closes_when_device_changes(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);

    f.fake.state().device.radio_freq = 915_000;
    f.session.send(Command::Refresh);
    settle(cx, f.window);

    assert!(
        !dialog_has_button(cx, &f, "Apply"),
        "the stale dialog must close"
    );
}

#[gpui_kit::test]
fn device_confirmation_is_disabled_after_disconnect(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);

    // One render after the state change, before the next-frame effect that
    // closes the dialog has run: the confirm button must already be disabled.
    in_app(cx, &f, |ui, cx| ui.apply_state(ConnState::Disconnected, cx));
    cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
        .unwrap();

    let confirm = button(cx, f.window, "Apply", true);

    assert_eq!(
        confirm.disabled(),
        Some(true),
        "every radio command button must be disabled after disconnect"
    );
    assert_eq!(confirm.description(), Some("Not connected"));
}

#[gpui_kit::test]
fn confirmation_closes_when_the_session_disconnects(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);

    f.session.send(Command::Disconnect);
    settle(cx, f.window);

    assert!(cx.update(|cx| matches!(f.ui.read(cx).state, ConnState::Disconnected)));
    assert!(!dialog_has_button(cx, &f, "Apply"));
}

#[gpui_kit::test]
fn dirty_form_does_not_cross_nodes(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let mut other = device(cx, &f);

    other.node_id = other_node();
    other.name = "Other radio".into();
    other.tx_power = 7;
    in_app(cx, &f, |ui, cx| {
        ui.apply_state(ConnState::Connected(other), cx);
    });
    settle(cx, f.window);

    assert_eq!(
        value_of(cx, f.window, "dev-name"),
        "Other radio",
        "a draft for the previous node must not appear as the new radio's settings"
    );
    assert_eq!(value_of(cx, f.window, "dev-power"), "7");
}

#[gpui_kit::test]
fn hidden_tcp_port_does_not_block_ble_save(cx: &mut TestAppContext) {
    let f = setup("settings:connection", cx);

    pick_transport(cx, &f, 2);
    replace_input(cx, &f, "tcp-port", "oops");
    pick_transport(cx, &f, 0);
    replace_input(cx, &f, "ble-device", "Demo Node");

    let before = f.fake.state().calls.len();
    let save = button(cx, f.window, "Save", false);

    click_snapshot(cx, &f, &save);

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).config.connection.ble_device.clone()),
        "Demo Node",
        "a BLE save must ignore a hidden invalid TCP port"
    );
    assert!(f.fake.state().calls.len() > before);
}

#[gpui_kit::test]
fn invalid_tcp_port_still_blocks_a_tcp_save(cx: &mut TestAppContext) {
    let f = setup("settings:connection", cx);

    pick_transport(cx, &f, 2);
    replace_input(cx, &f, "tcp-host", "radio.invalid");
    replace_input(cx, &f, "tcp-port", "oops");

    let save = button(cx, f.window, "Save", false);

    click_snapshot(cx, &f, &save);

    assert!(has_text(
        cx,
        f.window,
        "The TCP port must be a number from 0 to 65535"
    ));
    assert_ne!(
        cx.update(|cx| f.ui.read(cx).config.connection.tcp_host.clone()),
        "radio.invalid"
    );
}

#[gpui_kit::test]
fn settings_controls_fit_when_the_window_narrows_and_widens(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};

    let f = setup("settings:connection", cx);

    for width in [375., 640., 807., 808., 1200.] {
        cx.simulate_window_resize(f.window, size(px(width), px(800.)));
        settle(cx, f.window);
        cx.update_window(f.window, |_, window, _| {
            let body = window.find("settings-body").bounds();
            let nav = window.find("settings-nav").bounds();
            let heading = window.find("settings-heading").bounds();

            assert_eq!(heading.left() - body.left(), px(16.));
            assert_eq!(heading.top() - body.top(), px(16.));
            assert_eq!(
                heading.size.width,
                (body.size.width - px(32.)).min(px(760.))
            );
            assert_eq!(window.find("settings-foot").bounds().left(), nav.left());

            if width < 808. {
                assert!(nav.bottom() <= body.top());
            } else {
                assert!(nav.right() <= body.left());
                assert_eq!(nav.size.width, px(180.));
            }

            let texts = gpui_kit::base::test_support::texts(window);
            for label in ["Connection", "Device", "Channels"] {
                let id = crate::views::keyed_id("settings-tab", label);
                let tab = window.find(id.clone());
                let text = texts
                    .iter()
                    .find(|t| t.path().contains(&id))
                    .unwrap()
                    .bounds();

                assert_eq!(text.left() - tab.bounds().left(), px(32.));
                assert!(text.right() <= tab.bounds().right() - px(8.));
                assert_eq!(tab.checked(), Some(label == "Connection"));
                assert_eq!(tab.bounds().size.height, px(32.));
                assert!(tab.bounds().left() >= nav.left() + px(8.));
                assert!(tab.bounds().right() <= nav.right() - px(8.));
            }

            let close = window.find("settings-close").bounds();
            let save = window.find("settings-save").bounds();

            assert_eq!(close.size.height, px(28.));
            assert_eq!(save.size.height, px(28.));
            assert_eq!(save.left() - close.right(), px(8.));
            assert_eq!(body.right() - save.right(), px(16.));

            for id in ["ble-device", "ble-scan", "settings-save"] {
                let bounds = window.find(id).bounds();

                assert!(
                    bounds.size.width > px(24.) && bounds.right() <= body.right(),
                    "{id} at {width}px: {bounds:?} outside {body:?}"
                );
            }
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn settings_toggle_stays_under_the_pointer_after_clicks_and_resizes(cx: &mut TestAppContext) {
    use gpui_kit::{point, px, size};

    let f = setup("settings:connection", cx);

    for (width, scale) in [(1200., 2.), (375., 1.5), (1440., 1.5)] {
        cx.simulate_window_scale_factor_change(f.window, scale);
        cx.simulate_window_resize(f.window, size(px(width), px(800.)));
        settle(cx, f.window);
        for _ in 0..2 {
            let id = if cx.update(|cx| f.ui.read(cx).sidebar_open) {
                "hide-sidebar"
            } else {
                "show-sidebar"
            };
            cx.update_window(f.window, |_, window, _| {
                let toggle = window.find(id).bounds();

                assert_eq!(toggle.center(), point(px(26.), px(26.)));
                assert_eq!(toggle.size, size(px(28.), px(28.)));
            })
            .unwrap();
            raw_click(cx, f.window, id);
            settle(cx, f.window);
            assert_eq!(
                cx.update(|cx| f.ui.read(cx).sidebar_open),
                id == "show-sidebar"
            );
        }
    }
}

#[gpui_kit::test]
fn save_waits_for_a_change_then_closes_back_to_the_view_it_replaced(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    in_app(cx, &f, |ui, cx| {
        ui.open_settings(SettingsTab::Connection, cx);
    });
    settle(cx, f.window);
    assert_eq!(
        button(cx, f.window, "Save", false).disabled(),
        Some(true),
        "nothing to save yet"
    );

    replace_input(cx, &f, "ble-device", "Other Node");

    let save = button(cx, f.window, "Save", false);

    click_snapshot(cx, &f, &save);

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).config.connection.ble_device.clone()),
        "Other Node"
    );
    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
}

#[gpui_kit::test]
fn close_and_escape_drop_the_draft(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let saved = cx.update(|cx| f.ui.read(cx).config.connection.ble_device.clone());

    in_app(cx, &f, |ui, cx| {
        ui.open_settings(SettingsTab::Connection, cx);
    });
    settle(cx, f.window);
    replace_input(cx, &f, "ble-device", "Other Node");

    let close = button(cx, f.window, "Close", false);

    click_snapshot(cx, &f, &close);

    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).config.connection.ble_device.clone()),
        saved
    );

    in_app(cx, &f, |ui, cx| {
        ui.open_settings(SettingsTab::Connection, cx);
    });
    settle(cx, f.window);
    assert_eq!(
        value_of(cx, f.window, "ble-device"),
        saved,
        "a reopened page starts from the saved settings"
    );

    cx.update_window(f.window, |_, window, cx| {
        window.click("settings", cx);
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
}

#[gpui_kit::test]
fn whitespace_name_has_no_empty_confirmation(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-name", " Demo Node ");

    assert_eq!(
        button(cx, f.window, "Apply", false).disabled(),
        Some(true),
        "the trimmed name is unchanged, so Apply must stay disabled"
    );
}

#[gpui_kit::test]
fn settings_plan_rechecks_actor_before_ui_consumes_updates(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);
    assert!(has_text(cx, f.window, "TX power: 20 dBm → 18 dBm"));

    f.fake.state().device.radio_freq = 915_000;
    f.session.send(Command::Refresh);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.radio_freq == 915_000),
    );

    // Precondition: the UI has not consumed the refresh and the confirmation
    // button is still painted on the frame.
    assert_eq!(
        device(cx, &f).radio_freq,
        910_525,
        "the UI consumed the update"
    );
    assert!(
        dialog_has_button(cx, &f, "Apply"),
        "Apply confirm button must still be painted before raw dispatch"
    );

    raw_click(cx, f.window, "dialog-confirm");
    settle(cx, f.window);

    assert_eq!(
        f.fake.state().device.radio_freq,
        915_000,
        "a TX-power-only dialog reset the frequency the UI had not yet seen"
    );
}

/// The actor guard must compare the original untrimmed name.
#[gpui_kit::test]
fn r2_apply_accepts_untrimmed_device_name(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    f.fake.state().device.name = " Demo Node ".into();
    f.session.send(Command::Refresh);
    settle(cx, f.window);
    assert_eq!(device(cx, &f).name, " Demo Node ");

    replace_input(cx, &f, "dev-power", "18");

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);

    let confirm = button(cx, f.window, "Apply", true);

    click_snapshot(cx, &f, &confirm);

    assert_eq!(
        f.fake.state().device.tx_power,
        18,
        "legitimate Apply was refused"
    );
    assert!(!f.fake.state().frames.is_empty());
}

#[gpui_kit::test]
fn ctrl_b_in_a_settings_input_leaves_the_sidebar_open(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    cx.update_window(f.window, |_, window, cx| {
        window.click("dev-name", cx);
        window.press("secondary-b", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| window
            .try_find("sidebar")
            .is_some())
            .unwrap(),
        "Ctrl+B from an input collapsed it"
    );
    assert!(cx.update(|cx| f.ui.read(cx).sidebar_open));
}

#[gpui_kit::test]
fn a_device_report_leaves_a_focused_field_alone(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    cx.update_window(f.window, |_, window, cx| window.click("dev-name", cx))
        .unwrap();
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("dev-name").focused())
            .unwrap(),
        Some(true)
    );

    let original = value_of(cx, f.window, "dev-name");
    let mut report = device(cx, &f);

    report.name = "Updated by report".into();
    report.tx_power = 19;
    in_app(cx, &f, |ui, cx| {
        ui.apply_state(ConnState::Connected(report.clone()), cx);
    });
    settle(cx, f.window);

    assert_eq!(
        value_of(cx, f.window, "dev-name"),
        original,
        "a report refreshed the focused field"
    );
    assert_eq!(
        value_of(cx, f.window, "dev-power"),
        "19",
        "an unfocused field still refreshes from the report"
    );

    replace_input(cx, &f, "dev-name", "Edited name");
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("dev-name").focused())
            .unwrap(),
        Some(true)
    );

    let revert = button(cx, f.window, "Revert", false);

    click_snapshot(cx, &f, &revert);
    assert_eq!(
        value_of(cx, f.window, "dev-name"),
        "Updated by report",
        "Revert is a replacement and writes the field"
    );
}

#[gpui_kit::test]
fn an_older_report_callback_keeps_a_newer_confirmation(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "18");

    let mut report = device(cx, &f);

    report.radio_freq = 915_000;
    cx.update_window(f.window, |_, window, cx| {
        f.ui.update(cx, |ui, cx| {
            ui.apply_state(ConnState::Connected(report), cx);
        });
        window.render_frame(cx);

        let pos = window.find("dev-apply").bounds().center();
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
        window.render_frame(cx);

        assert!(
            window.try_find("dialog-confirm").is_some(),
            "new confirmation must be open before callback delivery"
        );
        assert!(window.simulate_next_frame(cx) > 0);
        window.render_frame(cx);
        assert!(
            window.try_find("dialog-confirm").is_some(),
            "an earlier report callback closed the newly opened valid confirmation"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn returning_to_the_device_tab_starts_a_new_form(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    replace_input(cx, &f, "dev-power", "17");
    cx.update_window(f.window, |_, window, cx| {
        window.click(crate::views::keyed_id("settings-tab", "Connection"), cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "ble-device"), "");

    cx.update_window(f.window, |_, window, cx| {
        window.click(crate::views::keyed_id("settings-tab", "Device"), cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(
        value_of(cx, f.window, "dev-power"),
        "20",
        "returning to Device kept the earlier draft"
    );
}

#[gpui_kit::test]
fn a_clean_skipped_field_catches_up_when_it_loses_the_focus(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    cx.update_window(f.window, |_, window, cx| window.click("dev-name", cx))
        .unwrap();
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("dev-name").focused())
            .unwrap(),
        Some(true)
    );

    let mut report = device(cx, &f);

    report.name = "Fresh name".into();
    report.tx_power = 19;
    report.radio_freq = 915_125;
    in_app(cx, &f, |ui, cx| {
        ui.apply_state(ConnState::Connected(report.clone()), cx);
    });
    settle(cx, f.window);

    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");
    assert_eq!(value_of(cx, f.window, "dev-power"), "19");
    assert_eq!(value_of(cx, f.window, "dev-freq"), "915.125");
    assert_eq!(
        button(cx, f.window, "Apply", false).disabled(),
        Some(true),
        "an untouched skipped field must not enable Apply"
    );

    cx.update_window(f.window, |_, window, cx| window.click("dev-power", cx))
        .unwrap();
    settle(cx, f.window);
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("dev-name").focused())
            .unwrap(),
        Some(false)
    );
    assert_eq!(
        value_of(cx, f.window, "dev-name"),
        "Fresh name",
        "an untouched skipped field must catch up to the latest report on blur"
    );
    assert_eq!(
        button(cx, f.window, "Apply", false).disabled(),
        Some(true),
        "Apply must stay disabled after blur catch-up"
    );

    report.name = "Second name".into();
    report.tx_power = 18;
    report.radio_freq = 915_250;
    in_app(cx, &f, |ui, cx| {
        ui.apply_state(ConnState::Connected(report), cx);
    });
    settle(cx, f.window);

    assert_eq!(
        value_of(cx, f.window, "dev-name"),
        "Second name",
        "a subsequent clean report must still refresh the form"
    );
    assert_eq!(value_of(cx, f.window, "dev-freq"), "915.25");
    assert_eq!(value_of(cx, f.window, "dev-power"), "19");

    cx.update_window(f.window, |_, window, cx| window.click("dev-name", cx))
        .unwrap();
    settle(cx, f.window);
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("dev-power").focused())
            .unwrap(),
        Some(false)
    );
    assert_eq!(
        value_of(cx, f.window, "dev-power"),
        "18",
        "the newly focused skipped field must also catch up on blur"
    );
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));
}

/// Returns the mounted [`crate::views::settings::device::DeviceView`] entity.
fn device_view(
    cx: &mut TestAppContext,
    f: &Fixture,
) -> gpui_kit::Entity<crate::views::settings::device::DeviceView> {
    cx.update(|cx| {
        let settings = f.shell.read(cx).settings.as_ref().unwrap().read(cx);

        settings
            .device
            .as_ref()
            .unwrap()
            .read(cx)
            .child
            .as_ref()
            .unwrap()
            .1
            .clone()
    })
}

/// Delivers a same-node device report with updated name, power, and frequency,
/// then settles the window.
fn deliver_report(cx: &mut TestAppContext, f: &Fixture, name: &str, power: u8) {
    let mut report = device(cx, f);

    report.name = name.into();
    report.tx_power = power;
    report.radio_freq = 915_125;
    in_app(cx, f, |ui, cx| {
        ui.apply_state(ConnState::Connected(report), cx);
    });
    settle(cx, f.window);
}

/// Opens Settings > Device, focuses `dev-name`, and delivers a report so
/// `dev-name` holds a skipped display value while unfocused fields refresh.
fn setup_skipped_name(cx: &mut TestAppContext) -> Fixture {
    let f = setup("settings:device", cx);

    cx.update_window(f.window, |_, w, cx| w.click("dev-name", cx))
        .unwrap();
    deliver_report(cx, &f, "Fresh name", 19);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");
    assert_eq!(value_of(cx, f.window, "dev-power"), "19");

    let view = device_view(cx, &f);

    assert_eq!(
        cx.update(|cx| view.read(cx).skipped.name.clone()),
        Some("Demo Node".into())
    );
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));
    f
}

#[gpui_kit::test]
fn clean_revert_matches_the_original_disabled_state(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    assert_eq!(button(cx, f.window, "Revert", false).disabled(), Some(true));
    cx.update_window(f.window, |_, w, cx| w.click("dev-name", cx))
        .unwrap();
    deliver_report(cx, &f, "Fresh name", 19);
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));
    assert_eq!(
        button(cx, f.window, "Revert", false).disabled(),
        Some(true),
        "a clean report must not enable Revert"
    );
}

#[gpui_kit::test]
fn a_truly_clean_form_keeps_revert_disabled(cx: &mut TestAppContext) {
    let f = setup("settings:device", cx);

    deliver_report(cx, &f, "Fresh name", 19);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Fresh name");
    assert_eq!(button(cx, f.window, "Revert", false).disabled(), Some(true));
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));
}

#[gpui_kit::test]
fn editing_back_to_the_skipped_display_is_no_net_edit(cx: &mut TestAppContext) {
    let f = setup_skipped_name(cx);

    replace_input(cx, &f, "dev-name", "Working draft");
    settle(cx, f.window);
    assert_ne!(button(cx, f.window, "Apply", false).disabled(), Some(true));
    replace_input(cx, &f, "dev-name", "Demo Node");
    settle(cx, f.window);
    assert_eq!(
        button(cx, f.window, "Apply", false).disabled(),
        Some(true),
        "returning to the exact skipped display must cancel the edit"
    );
    cx.update_window(f.window, |_, w, cx| w.click("dev-power", cx))
        .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Fresh name");
}

#[gpui_kit::test]
fn raw_edit_back_has_the_same_net_effect(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    let f = setup_skipped_name(cx);
    let view = device_view(cx, &f);
    let name = cx.update(|cx| view.read(cx).name_input.clone());

    cx.update_window(f.window, |_, w, cx| {
        name.update(cx, |s, cx| {
            s.replace_text_in_range(Some(0..9), "Working draft", w, cx);
            s.replace_text_in_range(Some(0..13), "Demo Node", w, cx);
        });
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));
    cx.update_window(f.window, |_, w, cx| w.click("dev-power", cx))
        .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Fresh name");
}

#[gpui_kit::test]
fn a_queued_reconcile_rechecks_current_focus(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;

    for (id, old) in [
        ("dev-name", "Demo Node"),
        ("dev-power", "20"),
        ("dev-freq", "910.525"),
    ] {
        let f = setup("settings:device", cx);

        cx.update_window(f.window, |_, w, cx| w.click(id, cx))
            .unwrap();
        deliver_report(cx, &f, "Fresh name", 19);
        assert_eq!(value_of(cx, f.window, id), old);

        let view = device_view(cx, &f);
        let input = cx.update(|cx| match id {
            "dev-name" => view.read(cx).name_input.clone(),
            "dev-power" => view.read(cx).power_input.clone(),
            _ => view.read(cx).freq_input.clone(),
        });

        cx.update_window(f.window, |_, w, cx| {
            w.blur(cx);
            w.render_frame(cx);
            assert!(view.read(cx).blur_sync_queued, "the reconcile is queued");
            w.focus(&input.focus_handle(cx), cx);
            assert!(w.simulate_next_frame(cx) > 0);
            assert_eq!(
                input.read(cx).value().as_str(),
                old,
                "queued reconcile wrote refocused {id}"
            );
            w.render_frame(cx);
        })
        .unwrap();
        settle(cx, f.window);
        assert_eq!(value_of(cx, f.window, id), old);
    }
}

#[gpui_kit::test]
fn a_queued_reconcile_preserves_an_unforwarded_edit(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    let f = setup_skipped_name(cx);
    let view = device_view(cx, &f);
    let name = cx.update(|cx| view.read(cx).name_input.clone());

    cx.update_window(f.window, |_, w, cx| {
        w.blur(cx);
        w.render_frame(cx);
        assert!(view.read(cx).blur_sync_queued);
        name.update(cx, |s, cx| {
            s.replace_text_in_range(Some(0..9), "User draft", w, cx);
        });
        assert_eq!(
            view.read(cx).skipped.name.as_deref(),
            Some("Demo Node"),
            "edit observer is still pending"
        );
        assert!(w.simulate_next_frame(cx) > 0);
        assert_eq!(
            name.read(cx).value().as_str(),
            "User draft",
            "queued reconcile replaced a live edit"
        );
        w.render_frame(cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "User draft");
}

#[gpui_kit::test]
fn a_queued_reconcile_does_not_write_after_a_node_switch(cx: &mut TestAppContext) {
    let f = setup_skipped_name(cx);
    let (old_view, old_name) = cx.update(|cx| {
        let settings = f.shell.read(cx).settings.as_ref().unwrap().read(cx);
        let view = &settings
            .device
            .as_ref()
            .unwrap()
            .read(cx)
            .child
            .as_ref()
            .unwrap()
            .1;

        (view.downgrade(), view.read(cx).name_input.downgrade())
    });
    let mut other = device(cx, &f);

    other.node_id = other_node();
    other.name = "Radio B".into();
    cx.update_window(f.window, |_, w, cx| {
        w.blur(cx);
        w.render_frame(cx);
        assert!(old_view.upgrade().unwrap().read(cx).blur_sync_queued);
        f.ui.update(cx, |ui, cx| {
            ui.apply_state(ConnState::Connected(other), cx);
        });
        assert!(w.simulate_next_frame(cx) > 0);
        assert_eq!(
            old_name.upgrade().unwrap().read(cx).value().as_str(),
            "Demo Node",
            "queued callback wrote the stale node A field after switching to B"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn an_earlier_opening_cannot_reconcile_the_new_form(cx: &mut TestAppContext) {
    let f = setup_skipped_name(cx);
    let old = device_view(cx, &f).downgrade();

    cx.update_window(f.window, |_, w, cx| {
        w.blur(cx);
        w.render_frame(cx);
        assert!(old.upgrade().unwrap().read(cx).blur_sync_queued);
    })
    .unwrap();
    in_app(cx, &f, |ui, cx| {
        ui.view = View::Settings(SettingsTab::Connection);
        cx.notify();
    });
    cx.update_window(f.window, |_, w, cx| w.render_frame(cx))
        .unwrap();
    assert_eq!(value_of(cx, f.window, "ble-device"), "");
    in_app(cx, &f, |ui, cx| {
        ui.view = View::Settings(SettingsTab::Device);
        cx.notify();
    });
    cx.update_window(f.window, |_, w, cx| w.render_frame(cx))
        .unwrap();

    let new = device_view(cx, &f);

    assert_ne!(
        new.entity_id(),
        old.entity_id(),
        "a new form opening really mounted"
    );
    cx.update_window(f.window, |_, w, cx| {
        assert!(w.simulate_next_frame(cx) > 0);
        w.render_frame(cx);
        assert_eq!(w.find("dev-name").value(), Some("Fresh name"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_marked_composition_is_not_reconciled_on_blur(cx: &mut TestAppContext) {
    use gpui_kit::{EntityInputHandler as _, Focusable as _};

    let f = setup_skipped_name(cx);
    let view = device_view(cx, &f);
    let (name, power) = cx.update(|cx| {
        (
            view.read(cx).name_input.clone(),
            view.read(cx).power_input.clone(),
        )
    });

    cx.update_window(f.window, |_, w, cx| {
        name.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(Some(0..9), "Demo Node", Some(9..9), w, cx);
            assert!(s.marked_text_range(w, cx).is_some());
        });
        w.focus(&power.focus_handle(cx), cx);
        w.render_frame(cx);
        assert!(w.simulate_next_frame(cx) > 0);
        w.render_frame(cx);
        assert_eq!(
            name.read(cx).value().as_str(),
            "Demo Node",
            "blur replaced marked text"
        );
        name.update(cx, |s, cx| {
            assert!(
                s.marked_text_range(w, cx).is_some(),
                "blur cleared composition"
            );
        });
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");
}

#[gpui_kit::test]
fn open_apply_reconciles_before_computing_its_diff(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    let f = setup_skipped_name(cx);
    let view = device_view(cx, &f);
    let power = cx.update(|cx| view.read(cx).power_input.clone());

    cx.update_window(f.window, |_, w, cx| {
        power.update(cx, |s, cx| {
            s.replace_text_in_range(Some(0..2), "18", w, cx);
        });
        assert!(view.read(cx).skipped.name.is_some());
        view.update(cx, |s, cx| s.open_apply(w, cx));
        w.render_frame(cx);
    })
    .unwrap();
    settle(cx, f.window);

    let shown = page(cx, f.window).join("\n");

    assert!(shown.contains("TX power: 19 dBm → 18 dBm"), "{shown}");
    assert!(
        !shown.contains("Name: Fresh name → Demo Node"),
        "Apply used the skipped display instead of the current baseline"
    );
    assert_eq!(value_of(cx, f.window, "dev-name"), "Fresh name");
}

#[gpui_kit::test]
fn repeated_reports_while_focused_still_refresh_other_fields(cx: &mut TestAppContext) {
    let f = setup_skipped_name(cx);

    deliver_report(cx, &f, "Newest name", 18);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");
    assert_eq!(
        value_of(cx, f.window, "dev-power"),
        "18",
        "skipped display must count as the canonical baseline on the next report"
    );
    assert_eq!(button(cx, f.window, "Apply", false).disabled(), Some(true));
    cx.update_window(f.window, |_, w, cx| w.click("dev-power", cx))
        .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Newest name");
}

#[gpui_kit::test]
fn a_queued_blur_event_rechecks_refocus(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;

    let f = setup_skipped_name(cx);

    cx.update_window(f.window, |_, w, _| w.activate_window())
        .unwrap();
    settle(cx, f.window);

    let view = device_view(cx, &f);
    let (name, power) = cx.update(|cx| {
        (
            view.read(cx).name_input.clone(),
            view.read(cx).power_input.clone(),
        )
    });

    cx.update_window(f.window, |_, w, cx| {
        assert!(
            w.is_window_active(),
            "headless window must deliver active focus events"
        );
        w.focus(&power.focus_handle(cx), cx);
        w.render_frame(cx);
        w.focus(&name.focus_handle(cx), cx);
        w.render_frame(cx);
        assert_eq!(
            name.read(cx).value().as_str(),
            "Demo Node",
            "blur event is still queued"
        );
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(
        cx.update_window(f.window, |_, w, _| w.find("dev-name").focused())
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        value_of(cx, f.window, "dev-name"),
        "Demo Node",
        "queued InputEvent::Blur wrote a refocused field"
    );
}

#[gpui_kit::test]
fn active_blur_preserves_a_marked_composition(cx: &mut TestAppContext) {
    use gpui_kit::{EntityInputHandler as _, Focusable as _};

    let f = setup_skipped_name(cx);

    cx.update_window(f.window, |_, w, _| w.activate_window())
        .unwrap();
    settle(cx, f.window);

    let view = device_view(cx, &f);
    let (name, power) = cx.update(|cx| {
        (
            view.read(cx).name_input.clone(),
            view.read(cx).power_input.clone(),
        )
    });

    cx.update_window(f.window, |_, w, cx| {
        assert!(w.is_window_active());
        name.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(Some(0..9), "Demo Node", Some(9..9), w, cx);
        });
        w.focus(&power.focus_handle(cx), cx);
        w.render_frame(cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");
    cx.update_window(f.window, |_, w, cx| {
        name.update(cx, |s, cx| assert!(s.marked_text_range(w, cx).is_some()));
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_retained_earlier_opening_cannot_reconcile_the_mounted_form(cx: &mut TestAppContext) {
    use gpui_kit::Render as _;

    let f = setup_skipped_name(cx);
    let old = device_view(cx, &f);
    let (name, settings) = cx.update(|cx| {
        (
            old.read(cx).name_input.clone(),
            f.shell.read(cx).settings.as_ref().unwrap().clone(),
        )
    });

    cx.update_window(f.window, |_, w, cx| {
        w.blur(cx);
        w.render_frame(cx);
        assert!(
            old.read(cx).blur_sync_queued,
            "the earlier form's callback is queued"
        );
        f.ui.update(cx, |ui, cx| {
            ui.view = View::Settings(SettingsTab::Connection);
            cx.notify();
        });
        settings.update(cx, |s, cx| {
            let _ = s.render(w, cx);
        });
        assert!(settings.read(cx).device.is_none());
        f.ui.update(cx, |ui, cx| {
            ui.view = View::Settings(SettingsTab::Device);
            cx.notify();
        });
        settings.update(cx, |s, cx| {
            let _ = s.render(w, cx);
        });

        let new = &settings
            .read(cx)
            .device
            .as_ref()
            .unwrap()
            .read(cx)
            .child
            .as_ref()
            .unwrap()
            .1;

        assert_ne!(old.entity_id(), new.entity_id(), "new form really mounted");
        assert!(
            old.read(cx).blur_sync_queued,
            "earlier callback has not been delivered"
        );
        assert_eq!(name.read(cx).value().as_str(), "Demo Node");
        assert!(w.simulate_next_frame(cx) > 0);
        assert_eq!(
            name.read(cx).value().as_str(),
            "Demo Node",
            "a retained stale form reconciled after a later opening mounted"
        );
        w.render_frame(cx);
        assert_eq!(w.find("dev-name").value(), Some("Fresh name"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_successful_apply_ends_the_old_skip_snapshot(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    let f = setup("settings:device", cx);

    cx.update_window(f.window, |_, w, cx| w.click("dev-name", cx))
        .unwrap();
    f.fake.state().device.name = "Fresh name".into();
    f.fake.state().device.tx_power = 19;
    f.fake.state().device.radio_freq = 915_125;
    f.session.send(Command::Refresh);
    settle(cx, f.window);
    assert_eq!(device(cx, &f).name, "Fresh name");
    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");

    let view = device_view(cx, &f);
    let name = cx.update(|cx| view.read(cx).name_input.clone());

    cx.update_window(f.window, |_, w, cx| {
        name.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(Some(0..9), "Committed name", Some(14..14), w, cx);
            assert!(s.marked_text_range(w, cx).is_some());
        });
    })
    .unwrap();
    settle(cx, f.window);

    let apply = button(cx, f.window, "Apply", false);

    click_snapshot(cx, &f, &apply);

    let confirm = button(cx, f.window, "Apply", true);

    click_snapshot(cx, &f, &confirm);
    assert_eq!(
        f.fake.state().device.name,
        "Committed name",
        "Apply really reached the fake radio"
    );
    assert_eq!(
        device(cx, &f).name,
        "Committed name",
        "the successful report reached Ui"
    );
    cx.update_window(f.window, |_, w, cx| {
        w.click("dev-name", cx);
        name.update(cx, |s, cx| s.unmark_text(w, cx));
    })
    .unwrap();
    settle(cx, f.window);
    replace_input(cx, &f, "dev-name", "Demo Node");
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "dev-name"), "Demo Node");
    assert_ne!(
        button(cx, f.window, "Apply", false).disabled(),
        Some(true),
        "a pre-Apply skip snapshot hid a new edit after successful Apply"
    );
}

mod sidebar_contacts_search_settings_craft {
    use super::*;

    #[gpui_kit::test]
    fn device_section_eyebrows_and_non_destructive_apply_modal(cx: &mut TestAppContext) {
        let f = setup("settings:device", cx);

        assert!(has_text(cx, f.window, "SETTINGS"));
        assert!(has_text(cx, f.window, "RADIO"));

        replace_input(cx, &f, "dev-power", "18");

        let apply = button(cx, f.window, "Apply", false);

        click_snapshot(cx, &f, &apply);
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("dialog-confirm").is_some()
                    && window.try_find("dialog-confirm-danger").is_none()
            })
            .unwrap(),
            "Device Apply confirmation must stay non-destructive (no dialog-confirm-danger)"
        );
    }
}
