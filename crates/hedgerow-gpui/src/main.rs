//! `hedgerow-gpui`: GPUI Kit desktop client over `hedgerow_core`.

mod app;
mod format;
mod notifier;
mod theme;
#[cfg(test)]
mod ui_tests;
mod views;

use std::fs::File;
use std::path::Path;

use gpui_kit::{
    AppContext as _, QuitMode, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, px,
    size,
};
use hedgerow_core::config::{Config, data_dir};
use hedgerow_core::fixtures;
use hedgerow_core::store::Store;

use crate::app::{Boot, Hooks, Shell};

/// Size past which the log file is moved to `hedgerow.log.1` at start.
const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// Installs the log subscriber. `RUST_LOG` overrides the default, which is
/// `info`.
///
/// Logs go to stderr and, outside UI-test mode, to `hedgerow.log` in the data
/// directory, so a launcher-started app leaves a trail. Panics are logged too.
fn init_logging(ui_test: bool) {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::prelude::*;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let log_path = data_dir().join("hedgerow.log");
    let file = (!ui_test).then(|| open_log(&log_path, LOG_ROTATE_BYTES));
    let file_layer = file.as_ref().and_then(|f| f.as_ref().ok()).and_then(|f| {
        let f = f.try_clone().ok()?;

        Some(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(f)),
        )
    });

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(file_layer)
        .try_init();

    if let Some(Err(e)) = file {
        tracing::warn!("log file {}: {e}", log_path.display());
    }

    let default_hook = std::panic::take_hook();

    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));
}

/// Opens `path` for appending, first moving it to `<path>.1` when it is over
/// `max` bytes.
///
/// Rotates only at start, so one very long run can grow past `max`.
fn open_log(path: &Path, max: u64) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }

    if std::fs::metadata(path).is_ok_and(|m| m.len() > max) {
        std::fs::rename(path, path.with_extension("log.1"))?;
    }

    File::options().create(true).append(true).open(path)
}

/// Reads the test hooks. The only place that touches the process environment.
fn hooks_from_env() -> Hooks {
    Hooks {
        exit_after_ms: std::env::var("HEDGEROW_EXIT_AFTER_MS")
            .ok()
            .and_then(|v| v.parse().ok()),
        start_view: std::env::var("HEDGEROW_START_VIEW").ok(),
    }
}

/// Opens the store and config. UI-test mode uses an in-memory store, the
/// default config and the demo radio, and never reads or writes the config
/// file or the data directory.
fn boot(
    ui_test: bool,
    hooks: Hooks,
    runtime: tokio::runtime::Handle,
) -> hedgerow_core::Result<Boot> {
    let theme = Some(theme::omarchy_theme_path());

    if ui_test {
        return Ok(Boot {
            store: Store::open_memory()?,
            config: Config::default(),
            fake: Some(fixtures::demo_radio()),
            hooks,
            runtime,
            theme,
        });
    }

    std::fs::create_dir_all(data_dir())?;

    Ok(Boot {
        config: Config::load()?,
        store: Store::open(&data_dir().join("hedgerow.db"))?,
        fake: None,
        hooks,
        runtime,
        theme,
    })
}

/// Entry point: sets up logging, the tokio runtime, configuration, and the
/// GPUI Kit window.
fn main() {
    let ui_test = std::env::var("HEDGEROW_UI_TEST").is_ok_and(|v| !v.is_empty() && v != "0");

    init_logging(ui_test);
    tracing::info!("starting");

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::error!("hedgerow: {e}");
            std::process::exit(1);
        }
    };
    let boot = match boot(ui_test, hooks_from_env(), runtime.handle().clone()) {
        Ok(boot) => boot,
        Err(e) => {
            tracing::error!("hedgerow: {e}");
            std::process::exit(1);
        }
    };
    let decorations = want_decorations(&boot.config.ui.decorations);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.bind_keys(app::key_bindings());

            let (titlebar, window_decorations) = if decorations {
                (
                    Some(TitlebarOptions {
                        title: Some("Hedgerow".into()),
                        ..TitlebarOptions::default()
                    }),
                    Some(WindowDecorations::Server),
                )
            } else {
                (None, Some(WindowDecorations::Client))
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1200.), px(800.)), cx)),
                titlebar,
                app_id: Some("hedgerow".to_string()),
                window_min_size: Some(size(px(360.), px(320.))),
                window_decorations,
                ..WindowOptions::default()
            };

            match gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("Hedgerow");
                cx.new(|cx| Shell::new(&boot, window, cx))
            }) {
                Ok((_handle, _shell)) => {
                    tracing::info!("window open");
                }
                Err(e) => {
                    tracing::error!("open window: {e}");
                    cx.quit();
                }
            }
        });

    drop(runtime);
}

/// Whether the window should carry a title bar. Config "on"/"off" wins; "auto"
/// keeps native decorations on macOS and Windows, and on Linux turns them off
/// only under a tiling compositor.
fn want_decorations(setting: &str) -> bool {
    match setting {
        "on" => true,
        "off" => false,
        _ => {
            if !cfg!(target_os = "linux") {
                return true;
            }

            let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
            let socket = |k: &str| std::env::var_os(k).is_some();

            !is_tiling_session(
                &desktop,
                socket("HYPRLAND_INSTANCE_SIGNATURE") || socket("SWAYSOCK") || socket("I3SOCK"),
            )
        }
    }
}

/// Heuristic: the session is a tiling window manager when a known tiler socket
/// is set or `XDG_CURRENT_DESKTOP` names one. Unknown desktops count as a DE
/// (decorations stay on).
fn is_tiling_session(xdg_current_desktop: &str, tiler_socket: bool) -> bool {
    const TILERS: &[&str] = &[
        "hyprland",
        "sway",
        "i3",
        "river",
        "niri",
        "bspwm",
        "dwm",
        "qtile",
        "xmonad",
        "awesome",
        "herbstluftwm",
        "leftwm",
        "mango",
        "wayfire",
    ];

    tiler_socket
        || xdg_current_desktop
            .split(':')
            .map(|s| s.trim().to_ascii_lowercase())
            .any(|s| TILERS.contains(&s.as_str()))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn should_append_below_the_limit_and_rotate_above_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/hedgerow.log");

        writeln!(open_log(&path, 10).unwrap(), "first").unwrap();
        writeln!(open_log(&path, 10).unwrap(), "second").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");

        writeln!(open_log(&path, 10).unwrap(), "third").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third\n");
        assert_eq!(
            std::fs::read_to_string(path.with_extension("log.1")).unwrap(),
            "first\nsecond\n"
        );
    }

    #[test]
    fn tiling_detection() {
        assert!(is_tiling_session("Hyprland", false));
        assert!(is_tiling_session("sway", false));
        assert!(is_tiling_session("", true));
        assert!(!is_tiling_session("GNOME", false));
        assert!(!is_tiling_session("KDE", false));
        assert!(!is_tiling_session("COSMIC", false));
        assert!(!is_tiling_session("", false));
        assert!(is_tiling_session("ubuntu:GNOME:i3", false));
    }

    #[test]
    fn explicit_setting_wins() {
        assert!(want_decorations("on"));
        assert!(!want_decorations("off"));
    }
}
