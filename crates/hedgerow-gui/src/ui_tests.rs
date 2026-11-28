//! Headless UI test harness: opens views in a GPUI Kit test window, bridges
//! real-time tokio session updates and the GPUI test clock, and inspects
//! painted texts and accessibility state.

#![allow(dead_code, reason = "harness helpers shared across UI test modules")]

mod channels;
mod chat;
mod contacts;
mod harness;
mod settings;
mod shell;

use std::time::{Duration, Instant};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, ElementId, Entity, EntityInputHandler,
    Global, InputEvent as _, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Point, Render, Role, TestAppContext, Window, WindowBounds,
    WindowOptions,
    base::test_support::{self, TextSnapshot},
    px, size,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use hedgerow_core::config::Config;
use hedgerow_core::fixtures;
use hedgerow_core::model::DeviceInfo;
use hedgerow_core::radio::FakeRadio;
use hedgerow_core::session::{ConnState, Session};
use hedgerow_core::store::Store;

use crate::app::{self, Boot, Hooks, Shell, Ui};
use crate::notifier;

/// Real-time timeout for waiting on asynchronous session effects.
const WAIT: Duration = Duration::from_secs(10);

/// Number of real-time polling rounds performed by [`settle`].
const SETTLE_ROUNDS: usize = 12;

/// Sleep duration between real-time polling rounds.
const POLL_STEP: Duration = Duration::from_millis(10);

/// Everything a UI test receives from [`setup`].
struct Fixture {
    /// Handle to the open 1200×800 headless test window.
    window: AnyWindowHandle,
    /// Root [`Shell`] view entity owning the active panes.
    shell: Entity<Shell>,
    /// Shared [`Ui`] state entity owned by the window's [`Shell`].
    ui: Entity<Ui>,
    /// In-memory demo radio driving the session.
    fake: FakeRadio,
    /// Session handle polled directly by [`wait_session`] without pumping GPUI.
    session: Session,
    /// Multi-thread tokio runtime kept alive for the session actor.
    _runtime: tokio::runtime::Runtime,
}

/// Marker global tracking whether `gpui_kit::init` and key bindings have run
/// on a [`TestAppContext`].
struct HarnessInit;

impl Global for HarnessInit {}

/// Initializes GPUI Kit and application key bindings once per
/// [`TestAppContext`].
fn init_harness(cx: &mut App) {
    if !cx.has_global::<HarnessInit>() {
        gpui_kit::init(cx);
        cx.bind_keys(app::key_bindings());
        cx.set_global(HarnessInit);
    }
}

/// Starts the real [`Shell`] on `view` (a `HEDGEROW_START_VIEW` value) over
/// the demo radio and an in-memory store, waits for the connection, and
/// returns the [`Fixture`].
fn setup(view: &str, cx: &mut TestAppContext) -> Fixture {
    cx.executor().allow_parking();

    // A test thread may have run an earlier test: start focused, with no posts.
    app::set_test_focus(true);
    notifier::take_posted();

    let fake = fixtures::demo_radio();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build test tokio runtime");
    let boot = Boot {
        store: Store::open_memory().expect("open in-memory store"),
        config: Config::default(),
        fake: Some(fake.clone()),
        hooks: Hooks {
            start_view: Some(view.into()),
            ..Hooks::default()
        },
        runtime: runtime.handle().clone(),
        theme: None,
    };
    let (window, shell) =
        open_test_window(cx, |window, cx| cx.new(|cx| Shell::new(&boot, window, cx)));
    let (ui, session) = cx.update(|cx| {
        let ui = shell.read(cx).ui().clone();
        let session = ui.read(cx).session.clone();

        (ui, session)
    });

    settle(cx, window);

    let connected = cx.update(|cx| matches!(ui.read(cx).state, ConnState::Connected(_)));

    assert!(connected, "the fake radio must be connected");

    Fixture {
        window,
        shell,
        ui,
        fake,
        session,
        _runtime: runtime,
    }
}

/// Polls the session's state every 5 ms in real time for at most [`WAIT`]
/// until `pred` holds, without pumping GPUI so the UI has not consumed the
/// updates yet.
fn wait_session(f: &Fixture, pred: impl Fn(&ConnState) -> bool) {
    let deadline = Instant::now() + WAIT;

    loop {
        if pred(&f.session.state()) {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "session did not reach the requested state: {:?}",
            f.session.state()
        );

        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `g` with mutable access to the fixture's [`Ui`] entity.
fn in_app<R>(
    cx: &mut TestAppContext,
    f: &Fixture,
    g: impl FnOnce(&mut Ui, &mut Context<Ui>) -> R,
) -> R {
    cx.update(|cx| f.ui.update(cx, g))
}

/// The connected device's report.
fn device(cx: &mut TestAppContext, f: &Fixture) -> DeviceInfo {
    cx.update(|cx| match &f.ui.read(cx).state {
        ConnState::Connected(device) => device.clone(),
        other => panic!("not connected: {other:?}"),
    })
}

/// A node id other than the demo radio's.
fn other_node() -> String {
    "99".repeat(32)
}

/// Opens `build` in a 1200×800 headless test window and renders its initial
/// frame.
fn open_test_window<V: Render>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> (AnyWindowHandle, Entity<V>) {
    let (w, view) = cx.update(|cx| {
        init_harness(cx);

        let bounds = Bounds {
            origin: Point::default(),
            size: size(px(1200.), px(800.)),
        };

        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..WindowOptions::default()
            },
            cx,
            build,
        )
        .expect("open test window")
    });

    cx.run_until_parked();
    cx.update_window(w, |_, window, cx| window.render_frame(cx))
        .expect("render initial test frame");

    (w, view)
}

/// Lets asynchronous session work settle in real time: twelve rounds of a
/// 10 ms real sleep, draining parked tasks, running pending next-frame
/// callbacks, and rendering a frame on `w`.
fn settle(cx: &mut TestAppContext, w: AnyWindowHandle) {
    for _ in 0..SETTLE_ROUNDS {
        std::thread::sleep(POLL_STEP);
        cx.run_until_parked();
        cx.update_window(w, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .expect("render settled frame");
    }
}

/// Pumps the foreground executor and renders frames in real time until `pred`
/// holds for `w`, or panics after [`WAIT`].
fn wait_until(
    cx: &mut TestAppContext,
    w: AnyWindowHandle,
    mut pred: impl FnMut(&mut Window) -> bool,
) {
    let deadline = Instant::now() + WAIT;

    loop {
        cx.run_until_parked();

        let ready = cx
            .update_window(w, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.render_frame(cx);
                pred(window)
            })
            .expect("wait_until: test window closed");

        if ready {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "condition not met within {WAIT:?}"
        );

        std::thread::sleep(POLL_STEP);
    }
}

/// Advances the GPUI test clock by `d`, drains parked tasks, runs pending
/// next-frame callbacks, and renders a fresh frame on `w`.
fn advance(cx: &mut TestAppContext, w: AnyWindowHandle, d: Duration) {
    cx.executor().advance_clock(d);
    cx.run_until_parked();
    cx.update_window(w, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
    })
    .expect("render frame after clock advance");
}

/// Every text recorded in the last frame of `w` (visible or clipped), in paint
/// order.
fn page(cx: &mut TestAppContext, w: AnyWindowHandle) -> Vec<String> {
    cx.update_window(w, |_, window, _| {
        test_support::texts(window)
            .into_iter()
            .map(|t| t.text().to_string())
            .collect()
    })
    .expect("read painted texts")
}

/// Every visible text recorded in the last frame of `w`, in paint order.
fn visible_page(cx: &mut TestAppContext, w: AnyWindowHandle) -> Vec<String> {
    cx.update_window(w, |_, window, _| {
        test_support::texts(window)
            .into_iter()
            .filter(TextSnapshot::visible)
            .map(|t| t.text().to_string())
            .collect()
    })
    .expect("read visible painted texts")
}

/// Every text of the last frame on `window` whose element path contains `id`,
/// in paint order.
fn texts_in_window(window: &Window, id: &ElementId) -> Vec<String> {
    test_support::texts(window)
        .into_iter()
        .filter(|t| t.path().contains(id))
        .map(|t| t.text().to_string())
        .collect()
}

/// Every text of [`page`] whose element path contains `id`, in paint order.
fn texts_in(cx: &mut TestAppContext, w: AnyWindowHandle, id: impl Into<ElementId>) -> Vec<String> {
    let id = id.into();

    cx.update_window(w, |_, window, _| texts_in_window(window, &id))
        .expect("read texts in element")
}

/// All recorded texts inside `main`, joined with `"\n"`.
fn main_text(cx: &mut TestAppContext, w: AnyWindowHandle) -> String {
    texts_in(cx, w, "main").join("\n")
}

/// Whether any recorded text of [`page`] equals `text`.
fn has_text(cx: &mut TestAppContext, w: AnyWindowHandle, text: &str) -> bool {
    page(cx, w).iter().any(|t| t == text)
}

/// The unique button labelled `label`, inside a `dialog` card when `dialog` is
/// `true` and outside one when `false`. Panics on 0 or 2+ matches.
fn button(
    cx: &mut TestAppContext,
    w: AnyWindowHandle,
    label: &str,
    dialog: bool,
) -> ElementSnapshot {
    let dialog_id = ElementId::from("dialog");

    cx.update_window(w, |_, window, _| {
        let mut matches: Vec<ElementSnapshot> = window
            .find_all_by_role(Role::Button)
            .into_iter()
            .filter(|el| el.label() == Some(label) && el.path().contains(&dialog_id) == dialog)
            .collect();

        assert_eq!(
            matches.len(),
            1,
            "expected one button labelled {label:?} (dialog: {dialog}), found {}",
            matches.len()
        );
        matches.pop().expect("match count checked above")
    })
    .expect("query buttons")
}

/// The unique button labelled `label` inside the element scope `scope`.
/// Panics on 0 or 2+ matches.
fn button_in(
    cx: &mut TestAppContext,
    w: AnyWindowHandle,
    scope: impl Into<ElementId>,
    label: &str,
) -> ElementSnapshot {
    let scope = scope.into();

    cx.update_window(w, |_, window, _| {
        let mut matches: Vec<ElementSnapshot> = window
            .within(scope.clone())
            .find_all_by_role(Role::Button)
            .into_iter()
            .filter(|el| el.label() == Some(label))
            .collect();

        assert_eq!(
            matches.len(),
            1,
            "expected one button labelled {label:?} in scope {scope:?}, found {}",
            matches.len()
        );
        matches.pop().expect("match count checked above")
    })
    .expect("query buttons in scope")
}

/// The accessibility value of the field with element id `id`.
fn value_of(cx: &mut TestAppContext, w: AnyWindowHandle, id: impl Into<ElementId>) -> String {
    let id = id.into();

    cx.update_window(w, |_, window, _| {
        if let Some(value) = window.find(id.clone()).value() {
            return value.to_string();
        }

        let mut multiline = window.within(id).find_all_by_role(Role::MultilineTextInput);

        if multiline.len() == 1 {
            return multiline
                .pop()
                .and_then(|el| el.value().map(str::to_string))
                .unwrap_or_default();
        }

        String::new()
    })
    .expect("read input value")
}

/// Dispatches a left click at the center of `id` on the frame already drawn in
/// `w`, with no frame rendered or tasks pumped before or between events.
fn raw_click(cx: &mut TestAppContext, w: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();

    cx.update_window(w, |_, window, cx| {
        let target = window.find(id);

        assert!(
            target.visible(),
            "raw_click target {:?} is not visible",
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
    .expect("raw_click");
}

/// Dispatches each keystroke in `keys` on the frame already drawn in `w`, with
/// no frame rendered or tasks pumped before or between keystrokes.
fn raw_keys(cx: &mut TestAppContext, w: AnyWindowHandle, keys: &[&str]) {
    cx.update_window(w, |_, window, cx| {
        for key in keys {
            let key = Keystroke::parse_with_os(key, cx.platform_info().os)
                .unwrap_or_else(|error| panic!("invalid test keystroke: {error}"));
            let key = if matches!(key.key.as_str(), "enter" | "tab") {
                window.dispatch_event(
                    KeyDownEvent {
                        keystroke: key.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                key
            } else {
                let key = key.with_simulated_ime();

                window.dispatch_keystroke(key.clone(), cx);
                key
            };

            window.dispatch_event(KeyUpEvent { keystroke: key }.to_platform_input(), cx);
        }
    })
    .expect("raw_keys");
}

/// Replaces the entire text of `entity` through its production
/// [`EntityInputHandler`] on `w`, without rendering a frame or pumping tasks.
fn raw_text<E: EntityInputHandler + 'static>(
    cx: &mut TestAppContext,
    w: AnyWindowHandle,
    entity: &Entity<E>,
    text: &str,
) {
    cx.update_window(w, |_, window, cx| {
        entity.update(cx, |state, cx| {
            let len = state.text_length_utf16(window, cx).unwrap_or(0);

            state.replace_text_in_range(Some(0..len), text, window, cx);
        });
    })
    .expect("raw_text");
}
