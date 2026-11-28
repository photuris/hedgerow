//! Tests of the headless UI test harness and its session bridge.

use gpui_kit::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Task, TestAppContext, TestSupportExt as _, Window, base::test_support, div,
};
use hedgerow_core::config::Config;
use hedgerow_core::fixtures;
use hedgerow_core::session::{Command, ConnState, Connector, Session, Update};
use hedgerow_core::store::Store;
use tokio::sync::broadcast::error::RecvError;

use super::{device, has_text, main_text, open_test_window, setup, wait_until};
use crate::app::{Boot, Hooks, Shell, View};
use crate::views;

/// Minimal view that subscribes to a [`Session`]'s broadcast channel, takes
/// one initial state snapshot, and updates solely from foreground `Update::State`
/// messages.
struct SessionProbe {
    /// Last connection state observed from the session.
    state: ConnState,
    /// Background subscription task driving updates onto the foreground.
    _task: Task<()>,
}

impl SessionProbe {
    /// Subscribes to `session`, snapshots its current state, and spawns the
    /// foreground update consumer.
    fn new(session: &Session, cx: &mut Context<Self>) -> Self {
        let mut rx = session.subscribe();
        let state = session.state();
        let task = cx.spawn(async move |this, cx| {
            loop {
                match rx.recv().await {
                    Ok(Update::State(next)) => {
                        let ok = this.update(cx, |this, cx| {
                            this.state = next;
                            cx.notify();
                        });

                        if ok.is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });

        Self { state, _task: task }
    }
}

impl Render for SessionProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let label = match self.state {
            ConnState::Connected(_) => "connected",
            ConnState::Disconnected => "disconnected",
            _ => "waiting",
        };

        div().id("main").test_support().child(views::text(label))
    }
}

#[gpui_kit::test]
fn the_shell_opens_on_the_placeholder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let boot = Boot {
        store: Store::open_memory().unwrap(),
        config: Config::default(),
        fake: Some(fixtures::demo_radio()),
        hooks: Hooks::default(),
        runtime: runtime.handle().clone(),
        theme: None,
    };
    let (w, _shell) = open_test_window(cx, |window, cx| cx.new(|cx| Shell::new(&boot, window, cx)));

    assert_eq!(main_text(cx, w), "Select a conversation");
}

#[gpui_kit::test]
fn setup_connects_the_demo_radio(cx: &mut TestAppContext) {
    let f = setup("contacts", cx);
    let expected_node = f.fake.state().device.node_id.clone();

    let (connected, node, view) = cx.update(|cx| {
        let ui = f.ui.read(cx);

        (
            matches!(ui.state, ConnState::Connected(_)),
            ui.node.clone(),
            ui.view.clone(),
        )
    });

    assert!(connected, "expected Ui state to be Connected");
    assert_eq!(node.as_deref(), Some(expected_node.as_str()));
    assert_eq!(view, View::Contacts);
    assert_eq!(device(cx, &f).node_id, expected_node);
    assert!(
        !main_text(cx, f.window).contains("Select a conversation"),
        "Contacts view must not show the empty-view placeholder"
    );
}

#[gpui_kit::test]
fn a_session_update_reaches_a_test_window(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let session = {
        let _guard = runtime.enter();

        Session::spawn(
            Store::open_memory().unwrap(),
            Config::default().connection,
            Connector::Fake(fixtures::demo_radio()),
        )
    };
    let (w, _probe) = open_test_window(cx, |_, cx| cx.new(|cx| SessionProbe::new(&session, cx)));

    wait_until(cx, w, |window| {
        test_support::texts(window)
            .iter()
            .any(|t| t.text() == "connected")
    });
    assert!(has_text(cx, w, "connected"));

    session.send(Command::Disconnect);

    wait_until(cx, w, |window| {
        test_support::texts(window)
            .iter()
            .any(|t| t.text() == "disconnected")
    });
    assert!(has_text(cx, w, "disconnected"));

    drop(session);
    drop(runtime);
}
