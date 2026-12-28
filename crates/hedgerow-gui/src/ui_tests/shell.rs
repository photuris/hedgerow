//! Headless UI tests for the shell: sidebar, divider resizing, shortcuts,
//! search, row context menu, archiving, and desktop notifications.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::{
    AppContext as _, ElementId, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Role, TestAppContext,
    base::test_support,
    point, px,
    test::{ElementSnapshot, TestWindowExt as _},
};
use hedgerow_core::model::{DeliveryStatus, Direction, NewMessage, NotifyMode, ThreadId};
use hedgerow_core::notify::Post;
use hedgerow_core::radio::IncomingMessage;
use hedgerow_core::session::{Command, ConnState};

use super::{
    Fixture, button, device, has_text, in_app, main_text, other_node, page, raw_click, settle,
    setup, texts_in, value_of, wait_session,
};
use crate::app::{self, SettingsTab, View};
use crate::format;
use crate::notifier;
use crate::views;

/// A `sender_ts` no earlier push used, so the store never folds two pushes.
fn fresh_ts() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(2_000_000_000);

    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// An incoming channel message row on slot 0, not yet stored.
fn incoming(text: &str) -> NewMessage {
    NewMessage {
        thread: ThreadId::Channel(0),
        direction: Direction::In,
        sender: Some("Alice".into()),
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

/// A direct message row from Alice, not yet stored.
fn direct_from_alice(text: &str) -> NewMessage {
    NewMessage {
        thread: alice(),
        sender: None,
        ..incoming(text)
    }
}

/// Element id of the sidebar's resize handle.
fn divider_id() -> ElementId {
    ElementId::from(("resizable-handle", 0usize))
}

/// Whether both the sidebar and its divider are present in the window.
fn sidebar_shown(cx: &mut TestAppContext, f: &Fixture) -> bool {
    cx.update_window(f.window, |_, window, _| {
        window.try_find("sidebar").is_some() && window.try_find(divider_id()).is_some()
    })
    .expect("query sidebar_shown")
}

/// Whether neither the sidebar nor its divider is present in the window.
fn sidebar_gone(cx: &mut TestAppContext, f: &Fixture) -> bool {
    cx.update_window(f.window, |_, window, _| {
        window.try_find("sidebar").is_none() && window.try_find(divider_id()).is_none()
    })
    .expect("query sidebar_gone")
}

/// Measured bounds width of the element `id`.
fn width_of(cx: &mut TestAppContext, f: &Fixture, id: impl Into<ElementId>) -> Pixels {
    let id = id.into();

    cx.update_window(f.window, |_, window, _| window.find(id).bounds().size.width)
        .expect("read width")
}

/// Dispatches a raw pointer down on the divider's center, moves past the drag
/// threshold, then moves to column `to` while holding the left mouse button,
/// and settles.
fn drag_divider(cx: &mut TestAppContext, f: &Fixture, to: f32) -> Pixels {
    let start: Point<Pixels> = cx
        .update_window(f.window, |_, window, _| {
            window.find(divider_id()).bounds().center()
        })
        .expect("find divider");

    cx.update_window(f.window, |_, window, cx| {
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position: start,
                pressed_button: None,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: start,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        // Move past the 2 px drag threshold to engage the handle's drag.
        window.dispatch_event(
            MouseMoveEvent {
                position: point(start.x + px(3.), start.y),
                pressed_button: Some(MouseButton::Left),
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseMoveEvent {
                position: point(px(to), start.y),
                pressed_button: Some(MouseButton::Left),
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("drag divider");
    settle(cx, f.window);

    start.y
}

/// Dispatches a raw pointer move at `(x, y)` with `pressed` and settles.
fn raw_move(cx: &mut TestAppContext, f: &Fixture, x: f32, y: Pixels, pressed: Option<MouseButton>) {
    cx.update_window(f.window, |_, window, cx| {
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position: point(px(x), y),
                pressed_button: pressed,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("raw_move");
    settle(cx, f.window);
}

/// Dispatches a raw left mouse-up at `(x, y)` and settles.
fn raw_up(cx: &mut TestAppContext, f: &Fixture, x: f32, y: Pixels) {
    cx.update_window(f.window, |_, window, cx| {
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(x), y),
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("raw_up");
    settle(cx, f.window);
}

/// Clicks the unique non-dialog button whose accessible label (or tooltip
/// description) equals `label`, then settles.
fn click_button(cx: &mut TestAppContext, f: &Fixture, label: &str) {
    let snap = button(cx, f.window, label, false);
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
    .expect("click_button");
    settle(cx, f.window);
}

/// Presses the platform secondary chord for `key` (Ctrl on Linux/Windows, Cmd
/// on macOS) and settles.
fn press_chord(cx: &mut TestAppContext, f: &Fixture, key: &str) {
    let chord = format!("secondary-{key}");

    cx.update_window(f.window, |_, window, cx| {
        window.press(&chord, cx);
    })
    .expect("press_chord");
    settle(cx, f.window);
}

/// Replaces the sidebar search box's text with `text` by clicking it, selecting
/// all, clearing, and typing `text`, then settles.
fn search_for(cx: &mut TestAppContext, f: &Fixture, text: &str) {
    cx.update_window(f.window, |_, window, cx| {
        window.click("search", cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);

        if !text.is_empty() {
            window.input(text, cx);
        }
    })
    .expect("search_for");
    settle(cx, f.window);
}

/// All rendered search result hit elements.
fn results(cx: &mut TestAppContext, f: &Fixture) -> Vec<ElementSnapshot> {
    cx.update_window(f.window, |_, window, _| window.find_all("search-hit"))
        .expect("find search hits")
}

/// Concatenated painted text inside search result `hit` (so inline marked
/// pieces join back into the original string).
fn hit_text(cx: &mut TestAppContext, f: &Fixture, hit: &ElementSnapshot) -> String {
    let path = hit.path().to_vec();

    cx.update_window(f.window, |_, window, _| {
        test_support::texts(window)
            .into_iter()
            .filter(|t| t.path().starts_with(&path))
            .map(|t| t.text().to_string())
            .collect::<Vec<_>>()
            .join("")
    })
    .expect("read hit text")
}

/// Every marked segment's painted text in paint order.
fn marks(cx: &mut TestAppContext, f: &Fixture) -> Vec<String> {
    cx.update_window(f.window, |_, window, _| {
        test_support::texts(window)
            .into_iter()
            .filter(|t| {
                t.path().iter().any(
                    |id| matches!(id, ElementId::NamedInteger(name, _) if name.as_ref() == "mark"),
                )
            })
            .map(|t| t.text().to_string())
            .collect()
    })
    .expect("read marks")
}

/// The newest stored message of the demo node that contains `needle`.
fn found(cx: &mut TestAppContext, f: &Fixture, needle: &str) -> hedgerow_core::model::Message {
    cx.update(|cx| {
        let ui = f.ui.read(cx);
        let node = ui.node.clone().unwrap();

        ui.store
            .search(&node, needle, 1)
            .unwrap()
            .pop()
            .unwrap_or_else(|| panic!("no stored message contains {needle:?}"))
    })
}

/// Unread count of `thread` on `node`.
fn unread_of(cx: &mut TestAppContext, f: &Fixture, node: &str, thread: &ThreadId) -> u32 {
    cx.update(|cx| {
        f.ui.read(cx)
            .store
            .threads(node)
            .unwrap()
            .into_iter()
            .find(|t| t.thread == *thread)
            .unwrap()
            .unread
    })
}

/// The stored notification mode of `thread` on `node`.
fn mode_of(cx: &mut TestAppContext, f: &Fixture, node: &str, thread: &ThreadId) -> NotifyMode {
    cx.update(|cx| {
        f.ui.read(cx)
            .store
            .threads(node)
            .unwrap()
            .into_iter()
            .find(|t| t.thread == *thread)
            .unwrap()
            .notify
    })
}

/// Element id for the sidebar row of `thread`.
fn thread_row_id(thread: &ThreadId) -> ElementId {
    views::keyed_id("thread-row", format!("{}:{}", thread.kind(), thread.key()))
}

/// Finds the sidebar thread row whose accessible label equals `title`.
fn row_titled(cx: &mut TestAppContext, f: &Fixture, title: &str) -> ElementSnapshot {
    cx.update_window(f.window, |_, window, _| {
        window
            .within("sidebar")
            .find_all_by_label(title)
            .into_iter()
            .find(|el| {
                el.path().iter().any(|id| {
                    matches!(id, ElementId::NamedChild(parent, _) if parent.as_ref() == &ElementId::from("thread-row"))
                })
            })
            .unwrap_or_else(|| panic!("row {title:?} missing"))
    })
    .expect("find row_titled")
}

/// Opens the right-click menu of the sidebar row titled `title`.
fn open_row_menu(cx: &mut TestAppContext, f: &Fixture, title: &str) {
    let row = row_titled(cx, f, title);
    let pos = row.bounds().center();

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
                button: MouseButton::Right,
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
                button: MouseButton::Right,
                position: pos,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("open_row_menu");
    settle(cx, f.window);
}

/// Queues a direct message `text` on the radio for `thread`, waits until the
/// session has stored it and the notifier has handled it, and returns its row
/// id.
fn push_and_wait(cx: &mut TestAppContext, f: &Fixture, thread: ThreadId, text: &str) -> i64 {
    let node = device(cx, f).node_id;

    f.fake.push_incoming(IncomingMessage {
        thread,
        sender: None,
        text: text.into(),
        sender_ts: fresh_ts(),
        path_len: None,
        snr: None,
    });

    let mut id = None;

    for _ in 0..500 {
        settle(cx, f.window);

        let row = cx.update(|cx| f.ui.read(cx).store.search(&node, text, 1).unwrap().pop());

        if let Some(row) = row {
            id = Some(row.id);

            break;
        }
    }

    let id = id.unwrap_or_else(|| panic!("{text:?} was never stored"));

    for _ in 0..500 {
        if notifier::handled(id) {
            return id;
        }

        settle(cx, f.window);
    }

    panic!("the notifier never handled row {id}");
}

/// Makes the UI show another radio than the one the session holds.
fn show_other_node(cx: &mut TestAppContext, f: &Fixture) {
    in_app(cx, f, |ui, cx| {
        ui.node = Some(other_node());
        cx.notify();
    });
}

/// Checks whether a button with accessible label `label` exists inside
/// `row-menu`.
fn has_menu_button(cx: &mut TestAppContext, f: &Fixture, label: &str) -> bool {
    cx.update_window(f.window, |_, window, _| {
        window
            .within("row-menu")
            .find_all_by_role(Role::Button)
            .into_iter()
            .any(|el| el.label() == Some(label))
    })
    .expect("query row-menu buttons")
}

#[gpui_kit::test]
fn sheet_and_controls_align_across_sidebar_collapse(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);

    for (width, scale) in [
        (1440., 1.5),
        (360., 1.5),
        (620., 2.),
        (375., 2.),
        (1200., 2.),
    ] {
        cx.simulate_window_scale_factor_change(f.window, scale);
        cx.simulate_window_resize(f.window, gpui_kit::size(px(width), px(800.)));
        settle(cx, f.window);
        cx.update_window(f.window, |_, window, _| {
            let sheet = window.find("main-sheet").bounds();
            let header = window.find("pane-head").bounds();
            let open = width >= 620.;
            let toggle = if open { "hide-sidebar" } else { "show-sidebar" };
            let button = window.find(toggle).bounds();

            assert_eq!(sheet.top(), px(6.));
            assert_eq!(sheet.bottom(), px(794.));
            assert_eq!(sheet.left(), px(if open { 260. } else { 6. }));
            assert_eq!(sheet.right(), px(width - 6.));
            assert_eq!(header.size.height, px(44.));
            assert_eq!(button.size, gpui_kit::size(px(28.), px(28.)));
            assert_eq!(button.center(), point(px(26.), px(26.)));
            assert!(window.find("mark-unread").bounds().right() <= sheet.right());

            if open {
                let search = window.find("search-wrap").bounds();

                assert_eq!(search.size.height, px(28.));
                assert_eq!(search.center().y, button.center().y);
                assert_eq!(
                    window.find("open-palette").bounds().center().y,
                    button.center().y
                );
                assert_eq!(window.find("nav-settings").bounds().size.height, px(32.));
            }
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn sidebar_divider_drag_sets_the_width_and_clamps_at_both_ends(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 260);
    assert_eq!(width_of(cx, &f, "sidebar"), px(260.));

    let y = drag_divider(cx, &f, 300.0);

    cx.update_window(f.window, |_, window, _| {
        let grip = window.find("resize-grip").bounds();
        assert_eq!(grip.center().y, window.find("sidebar").bounds().center().y);
        assert_eq!(grip.size.height, px(44.));
    })
    .unwrap();

    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 300);
    assert_eq!(width_of(cx, &f, "sidebar"), px(300.));
    assert_eq!(width_of(cx, &f, "main"), px(900.));

    raw_move(cx, &f, 9000.0, y, Some(MouseButton::Left));
    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 480);
    assert_eq!(width_of(cx, &f, "sidebar"), px(480.));

    raw_move(cx, &f, -9000.0, y, Some(MouseButton::Left));
    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 180);
    assert_eq!(width_of(cx, &f, "sidebar"), px(180.));

    raw_up(cx, &f, 180.0, y);
}

#[gpui_kit::test]
fn sidebar_divider_moves_without_a_drag_change_nothing(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    raw_move(cx, &f, 400.0, px(100.), None);

    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 260);
    assert_eq!(width_of(cx, &f, "sidebar"), px(260.));
}

#[gpui_kit::test]
fn sidebar_divider_drag_stops_on_mouse_up_and_keeps_the_config_in_step(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let y = drag_divider(cx, &f, 320.0);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("sidebar-resizing").is_some()
        })
        .unwrap(),
        "dragging marker must be present while resizing"
    );

    raw_up(cx, &f, 320.0, y);
    raw_move(cx, &f, 400.0, y, None);

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).sidebar_width),
        320,
        "no drag after the button is up"
    );
    assert_eq!(cx.update(|cx| f.ui.read(cx).config.ui.sidebar_width), 320);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("sidebar-resizing").is_none()
        })
        .unwrap(),
        "dragging marker must clear after mouse up"
    );
}

#[gpui_kit::test]
fn sidebar_toggle_button_collapses_and_reopens_keeping_the_width(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let y = drag_divider(cx, &f, 330.0);

    raw_up(cx, &f, 330.0, y);
    assert!(sidebar_shown(cx, &f));

    let hide_label = format!("Hide sidebar ({})", format::chord("B"));
    let show_label = format!("Show sidebar ({})", format::chord("B"));

    click_button(cx, &f, &hide_label);
    assert!(
        sidebar_gone(cx, &f),
        "collapsed means no sidebar and no divider"
    );
    assert_eq!(
        width_of(cx, &f, "main"),
        px(1200.),
        "only the main column is left"
    );

    click_button(cx, &f, &show_label);
    assert!(sidebar_shown(cx, &f));
    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 330);
    assert_eq!(width_of(cx, &f, "sidebar"), px(330.));
}

#[gpui_kit::test]
fn sidebar_folds_in_a_narrow_window_and_returns_when_it_widens(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let width = cx.update(|cx| f.ui.read(cx).sidebar_width);
    let resize = |cx: &mut TestAppContext, w: u32| {
        in_app(cx, &f, |ui, cx| ui.set_window_width(f64::from(w), cx));
        settle(cx, f.window);
    };
    let hide_label = format!("Hide sidebar ({})", format::chord("B"));
    let show_label = format!("Show sidebar ({})", format::chord("B"));

    resize(cx, width + 360);
    assert!(
        sidebar_shown(cx, &f),
        "room for the sidebar and the main pane"
    );

    resize(cx, width + 359);
    assert!(sidebar_gone(cx, &f), "too narrow folds it");

    resize(cx, width + 360);
    assert!(
        sidebar_shown(cx, &f),
        "widening brings a folded sidebar back"
    );

    click_button(cx, &f, &hide_label);
    resize(cx, 400);
    resize(cx, 1200);
    assert!(
        sidebar_gone(cx, &f),
        "a sidebar hidden by hand stays hidden"
    );

    click_button(cx, &f, &show_label);
    resize(cx, 400);
    assert!(sidebar_gone(cx, &f), "narrowing folds it again");

    click_button(cx, &f, &show_label);
    resize(cx, 1200);
    assert!(
        sidebar_shown(cx, &f),
        "a sidebar shown by hand while narrow stays shown"
    );
}

#[gpui_kit::test]
fn sidebar_ctrl_b_toggles_and_other_chords_do_not(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    press_chord(cx, &f, "b");
    assert!(sidebar_gone(cx, &f));

    press_chord(cx, &f, "b");
    assert!(sidebar_shown(cx, &f));

    cx.update_window(f.window, |_, window, cx| {
        window.press("b", cx);
        window.press("secondary-x", cx);
    })
    .unwrap();
    settle(cx, f.window);
    assert!(sidebar_shown(cx, &f), "a bare b and Ctrl+X leave it alone");
}

#[gpui_kit::test]
fn search_ctrl_f_opens_a_collapsed_sidebar_and_asks_the_box_for_focus(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    in_app(cx, &f, |ui, cx| ui.toggle_sidebar(cx));
    settle(cx, f.window);
    assert!(sidebar_gone(cx, &f));

    press_chord(cx, &f, "f");

    assert!(sidebar_shown(cx, &f));
    assert!(
        !cx.update(|cx| f.ui.read(cx).focus_search),
        "the search box took the focus request"
    );
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("search").focused())
            .unwrap(),
        Some(true),
        "the search box must have keyboard focus"
    );
}

#[gpui_kit::test]
fn search_two_characters_show_matching_results_and_update_as_you_type(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    search_for(cx, &f, "a");
    assert!(results(cx, &f).is_empty(), "one character shows no results");
    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);

    search_for(cx, &f, "ANTENNA");

    let shown = results(cx, &f);

    assert_eq!(shown.len(), 1, "{:?}", page(cx, f.window));

    let text = hit_text(cx, &f, &shown[0]);

    assert!(
        text.contains("Can you bring the antenna on Saturday?"),
        "{text}"
    );
    assert!(text.contains("Bob"), "the thread title: {text}");
    assert_eq!(marks(cx, &f), ["antenna"], "the text's own case is kept");

    search_for(cx, &f, "net");

    let shown = results(cx, &f);

    assert_eq!(shown.len(), 1, "{:?}", page(cx, f.window));

    let text = hit_text(cx, &f, &shown[0]);

    assert!(text.contains("Net starts at 8pm"), "{text}");
    assert!(text.contains("Alice"), "the sender: {text}");
    assert_eq!(marks(cx, &f), ["Net"]);
    assert!(!main_text(cx, f.window).contains("antenna"));
    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));
}

#[gpui_kit::test]
fn search_sender_matches_are_marked_too(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    search_for(cx, &f, "carol");

    assert_eq!(results(cx, &f).len(), 1);
    assert_eq!(marks(cx, &f), ["Carol"]);
}

#[gpui_kit::test]
fn search_lists_at_most_200_results(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = cx.update(|cx| f.ui.read(cx).node.clone().unwrap());

    in_app(cx, &f, |ui, cx| {
        for n in 0..250 {
            ui.store
                .insert_message(&node, &incoming(&format!("bulk line {n}")))
                .unwrap();
        }

        ui.bump(cx);
    });
    search_for(cx, &f, "bulk line");

    assert_eq!(results(cx, &f).len(), 200);
}

#[gpui_kit::test]
fn search_miss_says_no_messages_match(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    search_for(cx, &f, "zzzz");

    assert!(results(cx, &f).is_empty());
    assert!(main_text(cx, f.window).contains("No messages match"));
}

#[gpui_kit::test]
fn search_click_on_a_result_opens_its_thread_at_the_message(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let hit = found(cx, &f, "antenna");

    search_for(cx, &f, "antenna");
    raw_click(
        cx,
        f.window,
        ("search-hit-row", u64::try_from(hit.id).unwrap()),
    );
    settle(cx, f.window);

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(hit.thread.clone())
    );
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window
                .try_find(("flash", u64::try_from(hit.id).unwrap()))
                .is_some()
        })
        .unwrap(),
        "the found message is highlighted"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).reveal),
        None,
        "the request is used up"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).search.clone()),
        "antenna",
        "the box keeps its text"
    );
}

#[gpui_kit::test]
fn search_click_loads_a_message_older_than_the_newest_500(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = cx.update(|cx| f.ui.read(cx).node.clone().unwrap());
    let oldest = in_app(cx, &f, |ui, cx| {
        let oldest = ui
            .store
            .insert_message(&node, &incoming("zebra crossing ahead"))
            .unwrap()
            .unwrap();

        for n in 0..600 {
            ui.store
                .insert_message(&node, &incoming(&format!("filler {n}")))
                .unwrap();
        }

        ui.bump(cx);

        oldest
    });
    let oldest_key = u64::try_from(oldest).unwrap();

    in_app(cx, &f, |ui, cx| ui.select(ThreadId::Channel(0), cx));
    settle(cx, f.window);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find(("msg", oldest_key)).is_none()
        })
        .unwrap(),
        "a plain open shows only the newest 500"
    );

    search_for(cx, &f, "zebra");
    raw_click(cx, f.window, ("search-hit-row", oldest_key));
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find(("flash", oldest_key)).is_some()
        })
        .unwrap()
    );
}

#[gpui_kit::test]
fn search_escape_clears_the_box_and_returns_to_the_previous_view(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);

    search_for(cx, &f, "antenna");
    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));

    cx.update_window(f.window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(0))
    );
    assert_eq!(value_of(cx, f.window, "search"), "");
    assert!(results(cx, &f).is_empty());
}

#[gpui_kit::test]
fn search_shortening_the_text_returns_to_the_previous_view(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    search_for(cx, &f, "antenna");
    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));

    search_for(cx, &f, "a");

    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
    assert_eq!(value_of(cx, f.window, "search"), "a");
}

#[gpui_kit::test]
fn search_result_drawn_for_another_node_opens_nothing_and_marks_nothing_read(
    cx: &mut TestAppContext,
) {
    let f = setup("contacts", cx);

    search_for(cx, &f, "antenna");

    let hit_msg = found(cx, &f, "antenna");
    let hit_id = ("search-hit-row", u64::try_from(hit_msg.id).unwrap());
    let thread = hit_msg.thread;

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    f.fake.state().device.node_id = other_node();
    f.session.send(Command::Connect);
    wait_session(
        &f,
        |s| matches!(s, ConnState::Connected(d) if d.node_id == other_node()),
    );

    let mut unread = incoming("B has private unread history");

    unread.thread = thread.clone();
    cx.update(|cx| {
        f.ui.read(cx)
            .store
            .insert_message(&other_node(), &unread)
            .unwrap();
    });
    assert_eq!(unread_of(cx, &f, &other_node(), &thread), 1);

    // Apply B's state and dispatch the click on A's painted hit in one window
    // update so the test platform does not redraw between them.
    let next_state = f.session.state();

    cx.update_window(f.window, |_, window, cx| {
        f.ui.update(cx, |ui, cx| ui.apply_state(next_state, cx));

        let target = window
            .try_find(hit_id)
            .expect("stale search hit must still be painted before raw dispatch");

        assert!(target.visible());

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
                button: MouseButton::Left,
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
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    settle(cx, f.window);

    assert_eq!(unread_of(cx, &f, &other_node(), &thread), 1);
    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
        Some("The radio changed; action cancelled")
    );
    assert!(has_text(
        cx,
        f.window,
        "The radio changed; action cancelled"
    ));
}

#[gpui_kit::test]
fn search_result_for_a_replaced_channel_opens_nothing_and_marks_nothing_read(
    cx: &mut TestAppContext,
) {
    let f = setup("contacts", cx);
    let node = cx.update(|cx| f.ui.read(cx).node.clone().unwrap());
    let hit_id = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .insert_message(&node, &incoming("zebra crossing"))
            .unwrap()
            .unwrap()
    });

    search_for(cx, &f, "zebra");

    let row_id = ("search-hit-row", u64::try_from(hit_id).unwrap());

    cx.update(|cx| {
        let store = &f.ui.read(cx).store;
        let mut channels = store.channels(&node).unwrap();

        channels[0].secret = [0xEE; 16];
        store.replace_channels(&node, &channels).unwrap();
        store
            .insert_message(&node, &incoming("fresh unread in the new channel"))
            .unwrap();
    });
    assert!(
        cx.update_window(f.window, |_, window, _| window.try_find(row_id).is_some())
            .unwrap(),
        "stale search hit must still be painted before raw dispatch"
    );

    raw_click(cx, f.window, row_id);
    settle(cx, f.window);

    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));
    assert_eq!(
        unread_of(cx, &f, &node, &ThreadId::Channel(0)),
        1,
        "the new channel's unread must stay"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
        Some("The radio changed; action cancelled")
    );
    assert!(has_text(
        cx,
        f.window,
        "The radio changed; action cancelled"
    ));
}

#[gpui_kit::test]
fn ctrl_b_in_the_search_box_leaves_the_sidebar_open(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    cx.update_window(f.window, |_, window, cx| {
        window.click("search", cx);
        window.press("secondary-b", cx);
    })
    .unwrap();
    settle(cx, f.window);

    assert!(sidebar_shown(cx, &f));
}

#[gpui_kit::test]
fn ctrl_b_outside_inputs_still_toggles_the_sidebar(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);

    cx.update_window(f.window, |_, window, cx| window.blur(cx))
        .unwrap();
    settle(cx, f.window);
    assert_eq!(
        cx.update_window(f.window, |_, window, _| window.find("shell").focused())
            .unwrap(),
        Some(true)
    );

    press_chord(cx, &f, "b");
    assert!(sidebar_gone(cx, &f));

    press_chord(cx, &f, "b");
    assert!(sidebar_shown(cx, &f));
}

#[gpui_kit::test]
fn ctrl_comma_opens_settings_once(cx: &mut TestAppContext) {
    let f = setup("thread:channel:0", cx);

    press_chord(cx, &f, ",");

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Settings(SettingsTab::Connection)
    );

    in_app(cx, &f, |ui, cx| ui.open_settings(SettingsTab::Device, cx));
    press_chord(cx, &f, ",");

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Settings(SettingsTab::Device)
    );

    in_app(cx, &f, |ui, cx| ui.close_settings(cx));

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(0))
    );
}

#[gpui_kit::test]
fn notification_for_a_direct_message_when_unfocused(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    app::set_test_focus(false);

    let id = push_and_wait(cx, &f, alice(), "pingalpha");
    let posted = notifier::take_posted();

    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].id, id);
    assert_eq!(posted[0].count, 1);
    assert_eq!(posted[0].body, "pingalpha");
}

#[gpui_kit::test]
fn no_notification_while_focused(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    push_and_wait(cx, &f, alice(), "pingbravo");

    assert_eq!(notifier::take_posted(), Vec::<Post>::new());
}

#[gpui_kit::test]
fn muted_from_the_row_menu_stays_silent(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;

    open_row_menu(cx, &f, "Alice");
    click_button(cx, &f, "Mute");

    assert_eq!(mode_of(cx, &f, &node, &alice()), NotifyMode::Mute);

    let muted_id = views::keyed_id("muted", format!("contact:{}", alice().key()));

    assert!(
        cx.update_window(f.window, |_, window, _| window.try_find(muted_id).is_some())
            .unwrap(),
        "the muted row shows the bell-off icon"
    );

    app::set_test_focus(false);
    push_and_wait(cx, &f, alice(), "pingcharlie");

    assert_eq!(notifier::take_posted(), Vec::<Post>::new());
}

#[gpui_kit::test]
fn archive_from_the_row_menu_hides_the_dm_until_it_hears_again(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_row_menu(cx, &f, "Alice");
    click_button(cx, &f, "Archive");

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find(thread_row_id(&alice())).is_none()
        })
        .unwrap(),
        "the archived row is gone"
    );

    push_and_wait(cx, &f, alice(), "pingecho");

    row_titled(cx, &f, "Alice");
}

#[gpui_kit::test]
fn unarchive_from_the_archived_group_lists_the_dm_again(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_row_menu(cx, &f, "Alice");
    click_button(cx, &f, "Archive");
    click_button(cx, &f, "Show archived (1)");
    open_row_menu(cx, &f, "Alice");
    click_button(cx, &f, "Unarchive");

    row_titled(cx, &f, "Alice");
    assert!(
        !page(cx, f.window)
            .iter()
            .any(|t| t.starts_with("Hide archived")),
        "the archived group is gone once it is empty"
    );
}

#[gpui_kit::test]
fn row_menu_offers_no_archive_for_a_channel(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let title = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .threads(&node)
            .unwrap()
            .into_iter()
            .find(|t| t.thread == ThreadId::Channel(0))
            .unwrap()
            .title
    });

    open_row_menu(cx, &f, &title);
    button(cx, f.window, "Mark as read", false);

    assert!(
        !has_menu_button(cx, &f, "Archive") && !has_text(cx, f.window, "Archive"),
        "a channel row menu has no Archive"
    );
}

#[gpui_kit::test]
fn row_menu_marks_the_current_mode(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let title = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .threads(&node)
            .unwrap()
            .into_iter()
            .find(|t| t.thread == ThreadId::Channel(0))
            .unwrap()
            .title
    });

    open_row_menu(cx, &f, &title);

    button(cx, f.window, "✓ Mentions only", false);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window
                .try_find(views::keyed_id("menu-check", "Mentions only"))
                .is_some()
        })
        .unwrap()
    );
    button(cx, f.window, "All messages", false);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window
                .try_find(views::keyed_id("menu-check", "All messages"))
                .is_none()
        })
        .unwrap()
    );

    click_button(cx, &f, "All messages");
    open_row_menu(cx, &f, &title);

    button(cx, f.window, "✓ All messages", false);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window
                .try_find(views::keyed_id("menu-check", "All messages"))
                .is_some()
        })
        .unwrap()
    );
    button(cx, f.window, "Mentions only", false);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window
                .try_find(views::keyed_id("menu-check", "Mentions only"))
                .is_none()
        })
        .unwrap()
    );
}

#[gpui_kit::test]
fn posts_even_when_the_ui_node_lags(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;

    show_other_node(cx, &f);
    app::set_test_focus(false);

    push_and_wait(cx, &f, alice(), "pingdelta");

    let posted = notifier::take_posted();

    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].node, node);
}

#[gpui_kit::test]
fn notification_click_opens_the_rows_thread(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let id = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .insert_message(&node, &direct_from_alice("clickme"))
            .unwrap()
            .unwrap()
    });

    in_app(cx, &f, |ui, cx| ui.open_notification(&node, id, cx));
    settle(cx, f.window);

    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(alice())
    );
}

#[gpui_kit::test]
fn notification_click_for_another_radio_is_ignored(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let id = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .insert_message(&other_node(), &direct_from_alice("elsewhere"))
            .unwrap()
            .unwrap()
    });

    show_other_node(cx, &f);
    in_app(cx, &f, |ui, cx| ui.open_notification(&other_node(), id, cx));
    settle(cx, f.window);

    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
}

#[gpui_kit::test]
fn notification_click_waits_for_the_ui_node(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let id = cx.update(|cx| {
        f.ui.read(cx)
            .store
            .insert_message(&node, &direct_from_alice("not yet"))
            .unwrap()
            .unwrap()
    });

    show_other_node(cx, &f);
    in_app(cx, &f, |ui, cx| ui.open_notification(&node, id, cx));
    settle(cx, f.window);

    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
}

#[gpui_kit::test]
fn notification_click_for_a_replaced_channel_is_ignored(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let id = cx.update(|cx| {
        let store = &f.ui.read(cx).store;
        let id = store
            .insert_message(&node, &incoming("old channel text"))
            .unwrap()
            .unwrap();
        let mut channels = store.channels(&node).unwrap();

        channels[0].secret = [0xEE; 16];
        store.replace_channels(&node, &channels).unwrap();

        id
    });

    in_app(cx, &f, |ui, cx| ui.open_notification(&node, id, cx));
    settle(cx, f.window);

    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
}

#[gpui_kit::test]
fn enter_on_a_focused_cancel_still_confirms(cx: &mut TestAppContext) {
    use std::{cell::Cell, rc::Rc};

    use gpui_kit::{
        Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Window, div,
    };

    use crate::app::Ui;

    struct Probe {
        ui: Entity<Ui>,
        focus: FocusHandle,
        yes: Rc<Cell<u32>>,
        no: Rc<Cell<u32>>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let yes = self.yes.clone();
            let no = self.no.clone();

            div().key_context("Shell").child(views::confirm::confirm(
                views::confirm::ConfirmProps {
                    scope_id: "layer-settings".into(),
                    priority: 2,
                    title: "Confirm".into(),
                    lines: vec!["A change".into()],
                    confirm_label: "Apply".into(),
                    needs_connection: true,
                },
                &self.ui,
                &self.focus,
                move |_, _| yes.set(yes.get() + 1),
                move |_, _| no.set(no.get() + 1),
                cx,
            ))
        }
    }

    let f = setup("contacts", cx);
    let yes = Rc::new(Cell::new(0));
    let no = Rc::new(Cell::new(0));
    let (w, _) = super::open_test_window(cx, |window, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();

            window.focus(&focus, cx);

            Probe {
                ui: f.ui.clone(),
                focus,
                yes: yes.clone(),
                no: no.clone(),
            }
        })
    });

    settle(cx, w);
    cx.update_window(w, |_, window, cx| {
        assert_eq!(window.find("dialog").focused(), Some(true));
        window.press("tab", cx);
        assert_eq!(window.find("dialog-cancel").focused(), Some(true));
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, w);

    assert_eq!(
        yes.get(),
        1,
        "Enter should confirm from a focused child button"
    );
    assert_eq!(no.get(), 0);
}

#[gpui_kit::test]
fn the_archived_group_resets_when_the_sidebar_reopens(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    open_row_menu(cx, &f, "Alice");
    click_button(cx, &f, "Archive");
    click_button(cx, &f, "Show archived (1)");
    row_titled(cx, &f, "Alice");
    click_button(cx, &f, &format!("Hide sidebar ({})", format::chord("B")));
    assert!(sidebar_gone(cx, &f));
    click_button(cx, &f, &format!("Show sidebar ({})", format::chord("B")));
    assert!(sidebar_shown(cx, &f));
    assert!(
        has_text(cx, f.window, "Show archived (1)"),
        "reopened sidebar must start with its archived group collapsed; painted {:?}",
        page(cx, f.window)
    );
}

#[gpui_kit::test]
fn the_config_waits_until_the_drag_ends(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let y = drag_divider(cx, &f, 320.0);

    assert_eq!(cx.update(|cx| f.ui.read(cx).sidebar_width), 320);
    assert_eq!(cx.update(|cx| f.ui.read(cx).config.ui.sidebar_width), 260);
    raw_up(cx, &f, 320., y);
    assert_eq!(cx.update(|cx| f.ui.read(cx).config.ui.sidebar_width), 320);
}

#[gpui_kit::test]
fn store_cache_skips_requery_on_unrelated_ui_updates_and_invalidates_on_bump(
    cx: &mut TestAppContext,
) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let before = cx.update(|cx| f.ui.read(cx).cache_refreshes());

    assert!(before >= 1, "initial render must populate StoreCache");

    let contacts_first = cx.update(|cx| f.ui.read(cx).cached_contacts());

    in_app(cx, &f, |ui, cx| ui.show_toast("cache check".into(), cx));
    settle(cx, f.window);
    in_app(cx, &f, |ui, cx| {
        ui.now += 60;
        cx.notify();
    });
    settle(cx, f.window);
    in_app(cx, &f, |ui, cx| ui.drag_to(320, cx));
    settle(cx, f.window);

    let contacts_second = cx.update(|cx| f.ui.read(cx).cached_contacts());

    assert!(
        std::sync::Arc::ptr_eq(&contacts_first, &contacts_second),
        "cached_contacts must reuse the same snapshot while revision is unchanged"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).cache_refreshes()),
        before,
        "unrelated UI updates must not re-query SQLite"
    );

    in_app(cx, &f, |ui, cx| {
        ui.store
            .insert_message(&node, &incoming("fresh cached sidebar preview"))
            .unwrap();
        ui.bump(cx);
    });
    settle(cx, f.window);

    let contacts_after_bump = cx.update(|cx| f.ui.read(cx).cached_contacts());

    assert!(
        !std::sync::Arc::ptr_eq(&contacts_first, &contacts_after_bump),
        "bump() must invalidate cached_contacts too"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).cache_refreshes()),
        before + 1,
        "bump() must trigger exactly one StoreCache refresh"
    );
    assert!(
        texts_in(cx, f.window, "sidebar")
            .iter()
            .any(|t| t.contains("fresh cached sidebar preview")),
        "sidebar must show the newly inserted message after bump"
    );
}

#[gpui_kit::test]
fn search_drops_stale_background_result_after_query_change_revision_or_close(
    cx: &mut TestAppContext,
) {
    let f = setup("contacts", cx);
    let node = device(cx, &f).node_id;
    let pump_frame = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(f.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .expect("render frame");
    };
    let hit_texts = |cx: &mut TestAppContext| -> Vec<String> {
        results(cx, &f)
            .iter()
            .map(|hit| hit_text(cx, &f, hit))
            .collect()
    };

    // Sub-case A: out-of-order query change ("antenna" frozen -> "lunch" settles -> "antenna" released).
    {
        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("antenna".into(), cx));
        pump_frame(cx);
        gate.wait_captured();

        in_app(cx, &f, |ui, cx| ui.set_search("lunch".into(), cx));
        settle(cx, f.window);

        let texts = hit_texts(cx);

        assert_eq!(texts.len(), 1, "{texts:?}");
        assert!(texts[0].contains("Lunch tomorrow?"), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("antenna")), "{texts:?}");

        gate.release();
        settle(cx, f.window);

        let texts = hit_texts(cx);

        assert_eq!(
            texts.len(),
            1,
            "stale antenna snapshot must not overwrite lunch results: {texts:?}"
        );
        assert!(texts[0].contains("Lunch tomorrow?"), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("antenna")), "{texts:?}");
    }

    // Sub-case B: close Search while in flight (both pre-unmount completion re-check and normal unmount).
    {
        in_app(cx, &f, |ui, cx| ui.set_search(String::new(), cx));
        settle(cx, f.window);

        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("antenna".into(), cx));
        pump_frame(cx);
        gate.wait_captured();

        // Simulate view changing to Contacts before Shell unmounts Search.
        in_app(cx, &f, |ui, _| {
            ui.view = View::Contacts;
        });
        gate.release();

        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            cx.run_until_parked();
        }

        assert_eq!(
            cx.update(|cx| f.shell.read(cx).search_hits_len(cx)),
            Some(0),
            "background result must be dropped when view is no longer View::Search"
        );

        in_app(cx, &f, |_, cx| cx.notify());
        settle(cx, f.window);
        assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
        assert!(results(cx, &f).is_empty());

        // Normal notified close while in flight.
        in_app(cx, &f, |ui, cx| ui.set_search(String::new(), cx));
        settle(cx, f.window);

        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("antenna".into(), cx));
        pump_frame(cx);
        gate.wait_captured();

        in_app(cx, &f, |ui, cx| {
            ui.view = View::Contacts;
            cx.notify();
        });
        gate.release();
        settle(cx, f.window);

        assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
        assert!(results(cx, &f).is_empty());
    }

    // Sub-case C: revision bump while in flight (both pre-observer completion re-check and newer snapshot).
    {
        in_app(cx, &f, |ui, cx| ui.set_search(String::new(), cx));
        settle(cx, f.window);

        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("antenna".into(), cx));
        pump_frame(cx);
        gate.wait_captured();

        // Advance revision before Search's observer runs so the completion
        // re-check itself must drop the stale snapshot.
        in_app(cx, &f, |ui, _| {
            ui.revision += 1;
        });
        gate.release();

        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            cx.run_until_parked();
        }

        pump_frame(cx);
        assert!(
            results(cx, &f).is_empty(),
            "stale background snapshot with old revision must be dropped at completion"
        );

        in_app(cx, &f, |ui, cx| ui.set_search(String::new(), cx));
        settle(cx, f.window);

        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("antenna".into(), cx));
        pump_frame(cx);
        gate.wait_captured();

        in_app(cx, &f, |ui, cx| {
            ui.store
                .insert_message(&node, &incoming("antenna fresh"))
                .unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        let texts = hit_texts(cx);

        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts.iter().any(|t| t.contains("antenna fresh")),
            "{texts:?}"
        );

        gate.release();
        settle(cx, f.window);

        let texts = hit_texts(cx);

        assert_eq!(
            texts.len(),
            2,
            "older antenna snapshot must not overwrite newer snapshot with antenna fresh: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("antenna fresh")),
            "{texts:?}"
        );
    }
}

#[gpui_kit::test]
fn search_clears_retained_hits_on_node_switch_and_channel_replacement(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let node_a = device(cx, &f).node_id;
    let node_b = other_node();
    let pump_frame = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(f.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .expect("render frame");
    };

    // Load "antenna" hits on node A.
    search_for(cx, &f, "antenna");
    let shown = results(cx, &f);

    assert_eq!(shown.len(), 1);
    assert!(hit_text(cx, &f, &shown[0]).contains("antenna"));

    // Switch to node B with replacement search paused: retained node A hits
    // must be cleared immediately while node B is loading.
    {
        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| {
            ui.node = Some(node_b.clone());
            cx.notify();
        });
        pump_frame(cx);
        gate.wait_captured();
        pump_frame(cx);

        assert!(
            results(cx, &f).is_empty(),
            "retained node A hits must be cleared immediately on node switch"
        );
        assert!(!main_text(cx, f.window).contains("antenna"));
        assert!(main_text(cx, f.window).contains("Searching…"));

        gate.release();
        settle(cx, f.window);
        assert!(results(cx, &f).is_empty());
        assert!(main_text(cx, f.window).contains("No messages match"));
    }

    // Switch back to node A and load a channel-0 hit.
    in_app(cx, &f, |ui, cx| {
        ui.node = Some(node_a.clone());
        cx.notify();
    });
    settle(cx, f.window);

    let chan_hit_id = in_app(cx, &f, |ui, cx| {
        let id = ui
            .store
            .insert_message(&node_a, &incoming("beacon test"))
            .unwrap()
            .unwrap();

        ui.bump(cx);

        id
    });

    settle(cx, f.window);
    search_for(cx, &f, "beacon");
    let shown = results(cx, &f);

    assert_eq!(shown.len(), 1);
    assert!(hit_text(cx, &f, &shown[0]).contains("beacon test"));

    // Silently replace slot 0's secret in the store before StoreChanged/bump
    // arrives: clicking the already-captured hit must be refused by
    // open_message because hit.target.secret came atomically from search_snapshot.
    cx.update(|cx| {
        let store = &f.ui.read(cx).store;
        let mut channels = store.channels(&node_a).unwrap();

        channels[0].secret = [0xCC; 16];
        store.replace_channels(&node_a, &channels).unwrap();
    });

    let row_id = ("search-hit-row", u64::try_from(chan_hit_id).unwrap());

    assert!(
        cx.update_window(f.window, |_, window, _| window.try_find(row_id).is_some())
            .unwrap(),
        "captured search hit must remain painted before bump"
    );
    raw_click(cx, f.window, row_id);
    settle(cx, f.window);

    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
        Some("The radio changed; action cancelled")
    );

    // Now bump() arrives for the same-slot channel replacement while the
    // replacement search is paused: retained hits from the old channel secret
    // must be cleared immediately.
    {
        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.bump(cx));
        pump_frame(cx);
        gate.wait_captured();
        pump_frame(cx);

        assert!(
            results(cx, &f).is_empty(),
            "retained hits must be cleared immediately on same-slot channel replacement"
        );
        assert!(!main_text(cx, f.window).contains("beacon"));
        assert!(main_text(cx, f.window).contains("Searching…"));

        gate.release();
        settle(cx, f.window);
        assert!(results(cx, &f).is_empty());
        assert!(main_text(cx, f.window).contains("No messages match"));
    }

    // Gated silent-channel-replacement before delivery: pause a channel search
    // after search_snapshot captures its hit, replace slot 0's secret in SQLite
    // without bump(), release delivery, and click the delivered hit. Because
    // hit.target.secret came atomically from search_snapshot (not a separate
    // post-search channels() read), open_message must refuse it.
    {
        let lantern_id = in_app(cx, &f, |ui, cx| {
            let id = ui
                .store
                .insert_message(&node_a, &incoming("lantern signal"))
                .unwrap()
                .unwrap();

            ui.toast = None;
            ui.bump(cx);

            id
        });

        settle(cx, f.window);

        let gate = cx.update(|cx| f.ui.read(cx).arm_search_gate());

        in_app(cx, &f, |ui, cx| ui.set_search("lantern".into(), cx));
        pump_frame(cx);
        gate.wait_captured();

        cx.update(|cx| {
            let store = &f.ui.read(cx).store;
            let mut channels = store.channels(&node_a).unwrap();

            channels[0].secret = [0xDD; 16];
            store.replace_channels(&node_a, &channels).unwrap();
        });

        gate.release();
        settle(cx, f.window);

        let row_id = ("search-hit-row", u64::try_from(lantern_id).unwrap());

        assert!(
            cx.update_window(f.window, |_, window, _| window.try_find(row_id).is_some())
                .unwrap(),
            "delivered pre-replacement hit must be rendered before click"
        );
        raw_click(cx, f.window, row_id);
        settle(cx, f.window);

        assert!(
            matches!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Search(_)),
            "old snapshot must not be adopted into replacement channel at delivery"
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("The radio changed; action cancelled")
        );
    }
}

#[gpui_kit::test]
fn keyboard_nav_switches_threads_unread_and_number_chords_and_respects_modal(
    cx: &mut TestAppContext,
) {
    let f = setup("thread:channel:0", cx);
    let bob = ThreadId::Contact("b2".repeat(6));
    let press_key = |cx: &mut TestAppContext, key: &str| {
        cx.update_window(f.window, |_, window, cx| {
            window.press(key, cx);
        })
        .expect("press key");
        settle(cx, f.window);
    };

    // Opening Channel(0) marked Public read; Alt+Down moves to Channel(1) (#test)
    // and marks it read, then Alt+Up returns to Channel(0).
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(0))
    );

    press_key(cx, "alt-down");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(1))
    );

    press_key(cx, "alt-up");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(0))
    );

    // Move to Channel(1), then Alt+Shift+Down must skip read Channel(2) (#local)
    // and land on unread Contact(Alice).
    press_key(cx, "alt-down");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(1))
    );

    press_key(cx, "alt-shift-down");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(alice()),
        "Alt+Shift+Down must skip read #local and jump to unread Alice"
    );

    // Number chords select 1st (Public) and 5th (Bob) visible threads.
    press_chord(cx, &f, "1");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(ThreadId::Channel(0))
    );

    press_chord(cx, &f, "5");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Thread(bob)
    );

    // Switch to Contacts, open the Remove contact confirmation modal, and verify
    // Alt+Down is blocked by !Modal.
    in_app(cx, &f, |ui, cx| {
        ui.view = View::Contacts;
        cx.notify();
    });
    settle(cx, f.window);

    let first_key = f.fake.state().contacts[0].public_key.clone();
    let contact_row = views::keyed_id("contact-row", first_key);
    let remove = super::button_in(cx, f.window, contact_row, "Remove");
    let remove_pos = remove.bounds().center();

    cx.update_window(f.window, |_, window, cx| {
        let modifiers = window.modifiers();

        window.dispatch_event(
            MouseMoveEvent {
                position: remove_pos,
                pressed_button: None,
                modifiers,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: remove_pos,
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
                position: remove_pos,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("click remove contact");
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| window.try_find("dialog").is_some())
            .unwrap(),
        "remove confirmation modal must be open"
    );

    press_key(cx, "alt-down");
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Contacts,
        "Alt+Down must not switch threads while a Modal dialog is open"
    );
}

#[gpui_kit::test]
fn sidebar_polish_conn_chip_search_clear_sender_preview_and_mark_all_read(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);

    // Channel row preview shows sender name before the latest message.
    let public_texts = texts_in(cx, f.window, thread_row_id(&ThreadId::Channel(0)));

    assert!(
        public_texts
            .iter()
            .any(|t| t == "Alice: Net starts at 8pm on 910.525."),
        "Public row must include sender name in preview: {public_texts:?}"
    );

    // Search clear button appears when search is non-empty and clears search on click.
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("search-clear").is_none()
        })
        .unwrap(),
        "search-clear must be hidden when search is empty"
    );

    search_for(cx, &f, "net");
    assert!(matches!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Search(_)
    ));
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("search-clear").is_some()
        })
        .unwrap(),
        "search-clear must appear when search has text"
    );

    raw_click(cx, f.window, "search-clear");
    settle(cx, f.window);
    assert_eq!(value_of(cx, f.window, "search"), "");
    assert!(cx.update(|cx| f.ui.read(cx).search.is_empty()));
    assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("search-clear").is_none()
        })
        .unwrap(),
        "search-clear must hide again after clearing"
    );

    // Clicking conn-chip while connected opens Settings(Device).
    raw_click(cx, f.window, "conn-chip");
    settle(cx, f.window);
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Settings(SettingsTab::Device)
    );

    // Switch to Contacts, disconnect, and click inline Reconnect: must reconnect
    // without bubbling to conn-chip's Settings(Connection) handler.
    in_app(cx, &f, |ui, cx| {
        ui.view = View::Contacts;
        cx.notify();
    });
    settle(cx, f.window);

    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    settle(cx, f.window);

    assert!(
        cx.update_window(f.window, |_, window, _| {
            window.try_find("conn-reconnect").is_some()
        })
        .unwrap(),
        "conn-reconnect button must appear while disconnected"
    );

    raw_click(cx, f.window, "conn-reconnect");
    wait_session(&f, |s| matches!(s, ConnState::Connected(_)));
    settle(cx, f.window);

    assert!(
        cx.update(|cx| matches!(f.ui.read(cx).state, ConnState::Connected(_))),
        "clicking conn-reconnect must reconnect the session"
    );
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Contacts,
        "clicking conn-reconnect must stop propagation and keep the current view"
    );

    // Disconnect again on Contacts and click conn-chip outside conn-reconnect:
    // must open Settings(Connection).
    f.session.send(Command::Disconnect);
    wait_session(&f, |s| *s == ConnState::Disconnected);
    settle(cx, f.window);

    raw_click(cx, f.window, "conn-name");
    settle(cx, f.window);
    assert_eq!(
        cx.update(|cx| f.ui.read(cx).view.clone()),
        View::Settings(SettingsTab::Connection)
    );

    // Reconnect and click Mark all read: unread drops to 0 and button disables.
    f.session.send(Command::Connect);
    wait_session(&f, |s| matches!(s, ConnState::Connected(_)));
    settle(cx, f.window);

    assert!(cx.update(|cx| f.ui.read(cx).cached_unread_total()) > 0);
    assert_ne!(
        button(cx, f.window, "Mark all read", false).disabled(),
        Some(true),
        "mark-all-read must be enabled while unread messages exist"
    );

    click_button(cx, &f, "Mark all read");
    assert_eq!(cx.update(|cx| f.ui.read(cx).cached_unread_total()), 0);
    assert_eq!(
        button(cx, f.window, "Mark all read", false).disabled(),
        Some(true),
        "mark-all-read must be disabled when total unread is 0"
    );
}

mod palette_and_perf_shell {
    use hedgerow_core::model::{Contact, ContactKind};

    use super::*;
    use crate::views::toast::StatusTone;

    /// Presses `key` in the test window and settles.
    fn press_key(cx: &mut TestAppContext, f: &Fixture, key: &str) {
        cx.update_window(f.window, |_, window, cx| {
            window.press(key, cx);
        })
        .expect("press key");
        settle(cx, f.window);
    }

    /// Replaces the palette filter input's text with `text` and settles.
    fn type_palette_query(cx: &mut TestAppContext, f: &Fixture, text: &str) {
        cx.update_window(f.window, |_, window, cx| {
            window.click("palette-input", cx);
            window.press("secondary-a", cx);
            window.press("backspace", cx);

            if !text.is_empty() {
                window.input(text, cx);
            }
        })
        .expect("type_palette_query");
        settle(cx, f.window);
    }

    /// Accessible labels of every rendered palette row in order.
    fn palette_row_labels(cx: &mut TestAppContext, f: &Fixture) -> Vec<String> {
        cx.update_window(f.window, |_, window, _| {
            window
                .within("palette-list")
                .find_all_by_role(Role::Button)
                .into_iter()
                .filter_map(|el| el.label().map(str::to_string))
                .collect()
        })
        .expect("read palette row labels")
    }

    #[gpui_kit::test]
    fn ctrl_k_opens_focuses_escape_closes_and_modal_blocks(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);

        press_chord(cx, &f, "k");

        assert!(cx.update(|cx| f.ui.read(cx).palette_open));
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("palette").is_some()
                    && window.find(("palette-row", 0usize)).selected() == Some(true)
                    && window.find("palette-input").focused() == Some(true)
            })
            .unwrap(),
            "Ctrl+K must open palette, select the first row, and focus palette-input"
        );
        assert_eq!(
            texts_in(cx, f.window, "palette-footer"),
            ["↑↓", "navigate", "↵", "select", "Esc", "close"]
        );

        press_key(cx, &f, "escape");

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("palette").is_none() && window.find("shell").focused() == Some(true)
            })
            .unwrap(),
            "Escape must close palette and restore focus to shell"
        );

        // Open Remove contact confirmation modal and verify Ctrl+K is blocked by !Modal.
        let first_key = f.fake.state().contacts[0].public_key.clone();
        let contact_row = views::keyed_id("contact-row", first_key);
        let remove = super::super::button_in(cx, f.window, contact_row, "Remove");
        let pos = remove.bounds().center();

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
        .expect("open remove contact modal");
        settle(cx, f.window);

        assert!(
            cx.update_window(f.window, |_, window, _| window.try_find("dialog").is_some())
                .unwrap(),
            "remove confirmation modal must be open"
        );

        press_chord(cx, &f, "k");

        assert!(
            !cx.update(|cx| f.ui.read(cx).palette_open),
            "Ctrl+K must be blocked while another Modal is open"
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("palette").is_none()
            })
            .unwrap()
        );
    }

    #[gpui_kit::test]
    fn dedup_and_keyboard_navigation_selects_item(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);

        press_chord(cx, &f, "k");

        // Empty query: Alice has a visible DM, so she appears once (Conversations, not Contacts).
        let labels = palette_row_labels(cx, &f);
        let alice_count = labels.iter().filter(|l| l.as_str() == "Alice").count();

        assert_eq!(
            alice_count, 1,
            "Alice must appear once for empty query, not duplicated in Contacts: {labels:?}"
        );
        assert!(
            labels.iter().any(|l| l == "Carol"),
            "Carol has no DM so she must appear under Contacts: {labels:?}"
        );

        // Query "Ali": Alice appears once under Conversations and Contacts section is omitted.
        type_palette_query(cx, &f, "Ali");
        let labels = palette_row_labels(cx, &f);

        assert_eq!(labels, vec!["Alice"]);
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("palette-section-conversations").is_some()
                    && window.try_find("palette-section-contacts").is_none()
            })
            .unwrap(),
            "for query 'Ali', Alice must appear only in Conversations"
        );

        // Query Alice's hex key prefix "a1a1a1": title "Alice" does not match,
        // so Alice is absent from Conversations and surfaces once under Contacts.
        type_palette_query(cx, &f, "a1a1a1");
        let labels = palette_row_labels(cx, &f);

        assert_eq!(
            labels,
            vec!["Alice"],
            "searching Alice's hex key prefix must surface Alice once under Contacts"
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("palette-section-conversations").is_none()
                    && window.try_find("palette-section-contacts").is_some()
            })
            .unwrap(),
            "for hex prefix query 'a1a1a1', Alice must appear under Contacts only"
        );

        // Clear query and navigate with ArrowDown / ArrowUp + Enter.
        // Sidebar visible thread order: Public (0), #test (1), #local (2), ...
        type_palette_query(cx, &f, "");
        press_key(cx, &f, "down"); // -> #test (1)
        press_key(cx, &f, "down"); // -> #local (2)
        press_key(cx, &f, "up"); // -> #test (1)
        cx.update_window(f.window, |_, window, _| {
            let row = window.find(("palette-row", 1usize)).bounds();
            let cursor = window.find("palette-cursor").bounds();

            assert_eq!(row.size.height, px(32.));
            assert_eq!(cursor.center().y, row.center().y);
        })
        .unwrap();
        press_key(cx, &f, "enter");

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).view.clone()),
            View::Thread(ThreadId::Channel(1)),
            "ArrowDown/ArrowUp + Enter must open #test (Channel 1)"
        );
    }

    #[gpui_kit::test]
    fn live_shrink_clamps_selection_and_empty_enter_is_noop(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;

        // Sub-case (a): disconnect under query "send" shrinks connected actions 2 -> 0
        // and Enter is a safe no-op.
        press_chord(cx, &f, "k");
        type_palette_query(cx, &f, "send");

        let state = cx.update(|cx| {
            f.shell
                .read(cx)
                .palette_entity()
                .unwrap()
                .read(cx)
                .selection_state()
        });

        assert_eq!(state, (0, 2), "connected query 'send' must match 2 actions");
        press_key(cx, &f, "down");
        assert_eq!(
            cx.update(|cx| {
                f.shell
                    .read(cx)
                    .palette_entity()
                    .unwrap()
                    .read(cx)
                    .selection_state()
            }),
            (1, 2)
        );

        f.session.send(Command::Disconnect);
        wait_session(&f, |s| *s == ConnState::Disconnected);
        settle(cx, f.window);

        assert_eq!(
            cx.update(|cx| {
                f.shell
                    .read(cx)
                    .palette_entity()
                    .unwrap()
                    .read(cx)
                    .selection_state()
            }),
            (0, 0),
            "disconnect under 'send' must shrink connected actions 2 -> 0"
        );

        press_key(cx, &f, "enter");
        assert!(
            cx.update(|cx| f.ui.read(cx).palette_open),
            "Enter on empty palette must be a safe no-op"
        );
        assert_eq!(cx.update(|cx| f.ui.read(cx).view.clone()), View::Contacts);
        assert!(
            !f.fake
                .state()
                .calls
                .iter()
                .any(|c| c.starts_with("send_advert:"))
        );

        // Sub-case (b): live unchanged-query shrink 2 -> 1 -> 0 while the last row is selected.
        press_key(cx, &f, "escape");
        f.session.send(Command::Connect);
        wait_session(&f, |s| matches!(s, ConnState::Connected(_)));
        settle(cx, f.window);

        let make_zebra = |seed: u8, name: &str| Contact {
            public_key: format!("{seed:02x}").repeat(32),
            name: name.to_string(),
            kind: ContactKind::Chat,
            path_len: 0,
            last_advert: 1_760_000_000,
            lat: 0,
            lon: 0,
            last_modified: 1,
        };
        let mut contacts = cx.update(|cx| f.ui.read(cx).store.contacts(&node).unwrap());

        contacts.push(make_zebra(0x71, "Zebra Alpha"));
        contacts.push(make_zebra(0x72, "Zebra Beta"));
        in_app(cx, &f, |ui, cx| {
            ui.store.replace_contacts(&node, &contacts).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        press_chord(cx, &f, "k");
        type_palette_query(cx, &f, "zebra");
        press_key(cx, &f, "down");

        assert_eq!(
            cx.update(|cx| {
                f.shell
                    .read(cx)
                    .palette_entity()
                    .unwrap()
                    .read(cx)
                    .selection_state()
            }),
            (1, 2),
            "last matching row must be selected before live shrink"
        );

        // Shrink 2 -> 1 without changing the query.
        contacts.pop();
        in_app(cx, &f, |ui, cx| {
            ui.store.replace_contacts(&node, &contacts).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        assert_eq!(
            cx.update(|cx| {
                f.shell
                    .read(cx)
                    .palette_entity()
                    .unwrap()
                    .read(cx)
                    .selection_state()
            }),
            (0, 1),
            "live shrink 2 -> 1 must clamp selected 1 -> 0"
        );

        // Shrink 1 -> 0 without changing the query.
        contacts.pop();
        in_app(cx, &f, |ui, cx| {
            ui.store.replace_contacts(&node, &contacts).unwrap();
            ui.bump(cx);
        });
        settle(cx, f.window);

        assert_eq!(
            cx.update(|cx| {
                f.shell
                    .read(cx)
                    .palette_entity()
                    .unwrap()
                    .read(cx)
                    .selection_state()
            }),
            (0, 0),
            "live shrink 1 -> 0 must clamp selected 0 -> 0"
        );
    }

    #[gpui_kit::test]
    fn deferred_palette_focus_does_not_steal_after_close(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);

        // Sub-case A: open then close before the deferred next-frame callback runs.
        in_app(cx, &f, |ui, cx| ui.open_palette(cx));
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let (old_palette, old_input_focus) = cx.update(|cx| {
            let palette = f.shell.read(cx).palette_entity().unwrap();
            let focus = palette.read(cx).input_focus_handle(cx);

            (palette, focus)
        });

        cx.update_window(f.window, |_, window, cx| {
            assert!(
                !old_input_focus.is_focused(window),
                "deferred focus callback must still be pending before next frame"
            );
            f.ui.update(cx, |ui, cx| ui.close_palette(cx));
            assert!(window.simulate_next_frame(cx) > 0);
            assert!(
                !old_input_focus.is_focused(window),
                "closing palette before deferred frame must not steal focus back"
            );
        })
        .unwrap();
        drop(old_palette);

        // Sub-case B: palette_open flips false before layer teardown (layers.top()
        // still holds dialog_focus), proving the palette_open/palette_gen guard itself
        // stops focus theft.
        in_app(cx, &f, |ui, cx| ui.open_palette(cx));
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let input_focus = cx.update(|cx| {
            f.shell
                .read(cx)
                .palette_entity()
                .unwrap()
                .read(cx)
                .input_focus_handle(cx)
        });

        cx.update_window(f.window, |_, window, cx| {
            assert!(!input_focus.is_focused(window));
            f.ui.update(cx, |ui, _| {
                ui.palette_open = false;
            });
            assert!(window.simulate_next_frame(cx) > 0);
            assert!(
                !input_focus.is_focused(window),
                "deferred callback must check palette_open/palette_gen even while dialog_focus is still on LayerStack"
            );
        })
        .unwrap();

        // Clean up and check palette_gen mismatch too.
        in_app(cx, &f, |ui, cx| ui.open_palette(cx));
        cx.update_window(f.window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let gen_input_focus = cx.update(|cx| {
            f.shell
                .read(cx)
                .palette_entity()
                .unwrap()
                .read(cx)
                .input_focus_handle(cx)
        });

        cx.update_window(f.window, |_, window, cx| {
            assert!(!gen_input_focus.is_focused(window));
            f.ui.update(cx, |ui, _| {
                ui.palette_gen = ui.palette_gen.wrapping_add(1);
            });
            assert!(window.simulate_next_frame(cx) > 0);
            assert!(
                !gen_input_focus.is_focused(window),
                "deferred callback must reject stale palette_gen"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn stale_conversation_click_and_enter_are_refused_with_warning(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;

        // Case 1: row click when channel 0's secret changed silently in SQLite before delivery.
        press_chord(cx, &f, "k");
        cx.update(|cx| {
            let store = &f.ui.read(cx).store;
            let mut channels = store.channels(&node).unwrap();

            channels[0].secret = [0xAA; 16];
            store.replace_channels(&node, &channels).unwrap();
        });
        raw_click(cx, f.window, ("palette-row", 0usize));
        settle(cx, f.window);

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).view.clone()),
            View::Contacts,
            "stale row click must refuse selection after channel secret replacement"
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("The radio changed; action cancelled")
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast_tone),
            StatusTone::Warning
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-warning").is_some()
            })
            .unwrap()
        );

        // Case 2: Enter when channel 0's secret changed silently in SQLite before delivery.
        in_app(cx, &f, |ui, cx| {
            ui.toast = None;
            ui.bump(cx);
        });
        settle(cx, f.window);
        press_chord(cx, &f, "k");
        cx.update(|cx| {
            let store = &f.ui.read(cx).store;
            let mut channels = store.channels(&node).unwrap();

            channels[0].secret = [0xBB; 16];
            store.replace_channels(&node, &channels).unwrap();
        });
        press_key(cx, &f, "enter");

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).view.clone()),
            View::Contacts,
            "stale Enter must refuse selection after channel secret replacement"
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("The radio changed; action cancelled")
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-warning").is_some()
            })
            .unwrap()
        );

        // Case 3: Enter when node switched silently before delivery.
        in_app(cx, &f, |ui, cx| {
            ui.toast = None;
            ui.bump(cx);
        });
        settle(cx, f.window);
        press_chord(cx, &f, "k");
        in_app(cx, &f, |ui, _| {
            ui.node = Some(other_node());
        });
        press_key(cx, &f, "enter");

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).view.clone()),
            View::Contacts,
            "stale Enter must refuse selection after node switch"
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-warning").is_some()
            })
            .unwrap()
        );

        // Case 4: Contact row click when node switched silently before delivery.
        in_app(cx, &f, |ui, cx| {
            ui.node = Some(node.clone());
            ui.toast = None;
            ui.bump(cx);
        });
        settle(cx, f.window);
        press_chord(cx, &f, "k");
        type_palette_query(cx, &f, "Carol");
        in_app(cx, &f, |ui, _| {
            ui.node = Some(other_node());
        });
        raw_click(cx, f.window, ("palette-row", 0usize));
        settle(cx, f.window);

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).view.clone()),
            View::Contacts,
            "stale Contact row click must refuse selection after node switch"
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-warning").is_some()
            })
            .unwrap()
        );
    }

    #[gpui_kit::test]
    fn connected_action_refuses_stale_node_and_sends_guarded(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let original_node = device(cx, &f).node_id;

        // Sub-case A: UI already disconnected before Enter delivers -> refuses locally with toast-warning.
        press_chord(cx, &f, "k");
        type_palette_query(cx, &f, "send advert");
        in_app(cx, &f, |ui, _| {
            ui.state = ConnState::Disconnected;
        });
        press_key(cx, &f, "enter");

        assert!(!cx.update(|cx| f.ui.read(cx).palette_open));
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("The radio changed; action cancelled")
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-warning").is_some()
            })
            .unwrap()
        );
        assert!(
            !f.fake
                .state()
                .calls
                .iter()
                .any(|c| c.starts_with("send_advert:"))
        );

        // Sub-case B: session switches to a different radio while UI still holds original_node;
        // palette must send Command::Guarded(Guard::Node), so the session refuses it and never
        // calls send_advert on the replacement radio.
        in_app(cx, &f, |ui, cx| {
            let state = ui.session.state();

            ui.toast = None;
            ui.apply_state(state, cx);
        });
        settle(cx, f.window);

        press_chord(cx, &f, "k");
        type_palette_query(cx, &f, "send advert");

        // Switch radio behind the UI's back without pumping GPUI updates.
        let replacement = other_node();

        f.session.send(Command::Disconnect);
        wait_session(&f, |s| *s == ConnState::Disconnected);
        f.fake.state().device.node_id = replacement.clone();
        f.session.send(Command::Connect);
        wait_session(
            &f,
            |s| matches!(s, ConnState::Connected(d) if d.node_id == replacement),
        );

        assert_eq!(
            cx.update(|cx| f.ui.read(cx).connected_node()).as_deref(),
            Some(original_node.as_str()),
            "UI must still hold the original node before Enter fires"
        );

        press_key(cx, &f, "enter");

        assert!(
            !f.fake
                .state()
                .calls
                .iter()
                .any(|c| c.starts_with("send_advert:")),
            "guarded Send advert must be refused by session after radio switch: {:?}",
            f.fake.state().calls
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("The radio changed; action cancelled")
        );

        // Sub-case C: happy path while connected to the matching node sends the advert.
        press_chord(cx, &f, "k");
        type_palette_query(cx, &f, "send advert");
        press_key(cx, &f, "enter");

        assert!(
            f.fake
                .state()
                .calls
                .iter()
                .any(|c| c == "send_advert:false"),
            "connected Send advert must execute when node matches: {:?}",
            f.fake.state().calls
        );
    }

    #[gpui_kit::test]
    fn single_snapshot_cache_and_burst_store_changed_coalescing(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        let node = device(cx, &f).node_id;

        // Single Store::snapshot populates threads, channels, device, and unread_total in 1 refresh.
        let (revs_before, refreshes_before) = cx.update(|cx| {
            let ui = f.ui.read(cx);

            (ui.store_revisions(), ui.cache_refreshes())
        });

        in_app(cx, &f, |ui, cx| {
            ui.store
                .insert_message(&node, &incoming("snapshot check"))
                .unwrap();
            ui.bump(cx);
        });

        let (revs_after, refreshes_after, snap_unread, cached_unread) = cx.update(|cx| {
            let ui = f.ui.read(cx);
            let _threads = ui.cached_threads();
            let _channels = ui.cached_channels();
            let _device = ui.cached_device();
            let cached_unread = ui.cached_unread_total();
            let snap_unread = ui.store.snapshot(&node).unwrap().unread_total;

            (
                ui.store_revisions(),
                ui.cache_refreshes(),
                snap_unread,
                cached_unread,
            )
        });

        assert_eq!(cached_unread, snap_unread);
        assert_eq!(
            refreshes_after - refreshes_before,
            1,
            "all cached accessors for a revision must share a single Store::snapshot refresh"
        );
        assert!(revs_after.message_inserts > revs_before.message_inserts);

        settle(cx, f.window);

        // Burst coalescing: queue 5 incoming messages on the fake radio and wait for the
        // tokio session actor to persist all 5 without pumping GPUI, then settle once.
        let (rev_before_burst, refreshes_before_burst) = cx.update(|cx| {
            let ui = f.ui.read(cx);

            (ui.revision, ui.cache_refreshes())
        });

        for i in 0..5 {
            let marker = format!("burst-coalesce-{i}");

            f.fake.push_incoming(IncomingMessage {
                thread: ThreadId::Channel(0),
                sender: Some("Alice".into()),
                text: marker.clone(),
                sender_ts: fresh_ts(),
                path_len: None,
                snr: None,
            });

            // Wait for the session actor to persist this message and emit its own
            // Update::StoreChanged before pushing the next one, without pumping GPUI
            // so all 5 StoreChanged events accumulate in the broadcast buffer.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);

            loop {
                let done = cx.update(|cx| {
                    !f.ui
                        .read(cx)
                        .store
                        .search(&node, &marker, 1)
                        .unwrap()
                        .is_empty()
                });

                if done {
                    break;
                }

                assert!(
                    std::time::Instant::now() < deadline,
                    "session did not store {marker} in time"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        settle(cx, f.window);

        let (rev_after_burst, refreshes_after_burst) = cx.update(|cx| {
            let ui = f.ui.read(cx);

            (ui.revision, ui.cache_refreshes())
        });

        assert_eq!(
            rev_after_burst - rev_before_burst,
            1,
            "5 buffered Update::StoreChanged must coalesce into 1 revision bump"
        );
        assert_eq!(
            refreshes_after_burst - refreshes_before_burst,
            1,
            "coalesced burst must trigger only 1 Store::snapshot refresh"
        );
    }

    #[gpui_kit::test]
    fn status_tone_toast_markers_and_backward_compat_text(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);

        in_app(cx, &f, |ui, cx| ui.copy("hello", cx));
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("Copied")
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast_tone),
            StatusTone::Success
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-success").is_some()
            })
            .unwrap(),
            "copy() must render toast-success"
        );

        in_app(cx, &f, |ui, cx| ui.show_cancelled(cx));
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("The radio changed; action cancelled")
        );
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast_tone),
            StatusTone::Warning
        );
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-warning").is_some()
            })
            .unwrap(),
            "show_cancelled() must render toast-warning"
        );

        in_app(cx, &f, |ui, cx| {
            ui.report(
                "Could not save",
                &hedgerow_core::Error::Invalid("bad input".into()),
                cx,
            );
        });
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("Could not save: invalid: bad input")
        );
        assert_eq!(cx.update(|cx| f.ui.read(cx).toast_tone), StatusTone::Error);
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-error").is_some()
            })
            .unwrap(),
            "report() must render toast-error"
        );

        in_app(cx, &f, |ui, cx| ui.show_toast("Heads up".into(), cx));
        settle(cx, f.window);
        assert_eq!(
            cx.update(|cx| f.ui.read(cx).toast.clone()).as_deref(),
            Some("Heads up")
        );
        assert_eq!(cx.update(|cx| f.ui.read(cx).toast_tone), StatusTone::Info);
        assert!(
            cx.update_window(f.window, |_, window, _| {
                window.try_find("toast-info").is_some()
            })
            .unwrap(),
            "show_toast() must render toast-info"
        );
    }

    #[gpui_kit::test]
    fn wraparound_scrolls_last_row_into_view_at_full_row_height(cx: &mut TestAppContext) {
        let f = setup("contacts", cx);
        press_chord(cx, &f, "k");

        let len = palette_row_labels(cx, &f).len();
        assert!(len > 12, "fixture should overflow 360px palette viewport");

        cx.update_window(f.window, |_, window, _| {
            let first = window.find(("palette-row", 0usize));
            assert_eq!(
                first.bounds().size.height,
                crate::views::ROW_H,
                "unfiltered palette rows must not flex-shrink below ROW_H"
            );
        })
        .unwrap();

        press_key(cx, &f, "up");
        cx.update_window(f.window, |_, window, _| {
            let list = window.find("palette-list").bounds();
            let last = window.find(("palette-row", len - 1));
            let last_bounds = last.bounds();
            assert_eq!(last.selected(), Some(true));

            assert!(last.visible(), "wrapped last row must be visible: {last:?}");
            assert_eq!(last_bounds.size.height, crate::views::ROW_H);
            assert!(
                last_bounds.top() >= list.top() && last_bounds.bottom() <= list.bottom(),
                "wrapped last row ({last_bounds:?}) must sit inside palette list ({list:?})"
            );
        })
        .unwrap();
    }
}
