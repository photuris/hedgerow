//! Root shell view and boot configuration shared with `main`.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, TestSupportExt as _, Window, component::ActiveTheme as _, div,
};
use hedgerow_core::config::Config;
use hedgerow_core::radio::FakeRadio;
use hedgerow_core::store::Store;
use tokio::sync::mpsc::unbounded_channel;

use crate::theme::{self, Theme, Watcher};
use crate::views;

/// The test hooks, read from the environment once in `main`.
#[derive(Clone, Default)]
pub struct Hooks {
    /// `HEDGEROW_EXIT_AFTER_MS`: exit after this many milliseconds.
    pub exit_after_ms: Option<u64>,
    /// `HEDGEROW_START_VIEW`: the initial view.
    #[allow(dead_code, reason = "read when view routing is wired into the shell")]
    pub start_view: Option<String>,
}

/// Everything `main` hands to [`Shell::new`].
#[derive(Clone)]
pub struct Boot {
    /// The message store.
    #[allow(dead_code, reason = "handed to the session when state is wired")]
    pub store: Store,
    /// The loaded (or default) configuration.
    pub config: Config,
    /// The demo radio in UI-test mode; `None` connects a real radio.
    #[allow(dead_code, reason = "handed to the session when state is wired")]
    pub fake: Option<FakeRadio>,
    /// The test hooks.
    pub hooks: Hooks,
    /// Multi-thread tokio runtime handle for radio session tasks.
    #[allow(dead_code, reason = "handed to the session when state is wired")]
    pub runtime: tokio::runtime::Handle,
    /// The Omarchy colors file to read and watch; `None` only in tests.
    pub theme: Option<PathBuf>,
}

/// Root view of the Hedgerow window: manages theme updates, the exit hook,
/// root focus, and the main pane.
pub struct Shell {
    /// Active Omarchy theme, if one is present on disk.
    theme: Option<Theme>,
    /// Root keyboard focus handle.
    focus_handle: FocusHandle,
    /// Whether the first frame log marker has already been emitted.
    logged_first_frame: bool,
    /// Window subscriptions kept alive with the shell.
    _subscriptions: Vec<Subscription>,
    /// Background tasks owned by the shell (theme watch, exit hook).
    /// Declared before `_theme_watcher` so the channel receiver drops before
    /// the watcher thread stops and drops its sender.
    _tasks: Vec<Task<()>>,
    /// Keeps the Omarchy theme watcher alive while the shell lives.
    _theme_watcher: Option<Watcher>,
}

impl Shell {
    /// Creates the root shell view, applies the initial theme, starts the
    /// Omarchy theme watcher and optional exit hook, and takes focus.
    pub fn new(boot: &Boot, window: &mut Window, cx: &mut Context<Shell>) -> Shell {
        let initial_theme = boot.theme.as_deref().and_then(|path| {
            if path == theme::omarchy_theme_path() {
                theme::detect()
            } else {
                theme::detect_at(path)
            }
        });

        theme::apply(initial_theme.as_ref(), window.appearance(), cx);

        let observe_appearance = cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme.is_some() {
                return;
            }

            theme::apply(None, window.appearance(), cx);
            window.refresh();
            cx.notify();
        });

        let mut tasks = Vec::new();
        let theme_watcher = boot.theme.as_deref().and_then(|path| {
            let (tx, mut rx) = unbounded_channel();
            let send = move |t| {
                // The receiver is gone only at shutdown.
                let _ = tx.send(t);
            };
            let watched = if path == theme::omarchy_theme_path() {
                theme::watch(send)
            } else {
                theme::watch_at(path, send)
            };
            let watcher = watched
                .inspect_err(|e| tracing::warn!("watch theme: {e}"))
                .ok()
                .flatten()?;

            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Some(t) = rx.recv().await {
                    let ok = this.update_in(cx, |this, window, cx| {
                        this.theme = Some(t.clone());
                        theme::apply(Some(&t), window.appearance(), cx);
                        window.refresh();
                        cx.notify();
                    });

                    if ok.is_err() {
                        break;
                    }
                }
            }));

            Some(watcher)
        });

        if let Some(ms) = boot.hooks.exit_after_ms {
            tasks.push(cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                cx.update(|cx| cx.quit());
            }));
        }

        let focus_handle = cx.focus_handle();

        window.focus(&focus_handle, cx);

        Shell {
            theme: initial_theme,
            focus_handle,
            logged_first_frame: false,
            _subscriptions: vec![observe_appearance],
            _tasks: tasks,
            _theme_watcher: theme_watcher,
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.logged_first_frame {
            self.logged_first_frame = true;
            tracing::info!("first frame");
        }

        let theme = cx.theme();

        div()
            .id("shell")
            .test_support()
            .key_context("Shell")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(views::TEXT_BODY)
            .child(
                div()
                    .id("main")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted_foreground)
                    .child(views::text("Select a conversation")),
            )
    }
}
