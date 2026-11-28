//! Omarchy theme detection, GPUI Kit token mapping, and live change watching.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Hsla, Rgba, SharedString, WindowAppearance,
    component::{Theme as KitTheme, ThemeMode, ThemeRegistry, try_parse_color},
    px,
};
use notify::{EventKind, RecursiveMode, Watcher as _};
use serde::{Deserialize, Serialize};

/// How long to collect a burst of file events before re-reading the theme.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// Colour scheme read from an Omarchy `colors.toml`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Theme {
    /// "dark" or "light".
    pub mode: String,
    /// Key to "#rrggbb".
    pub colors: BTreeMap<String, String>,
}

/// `$XDG_STATE_HOME` or `~/.local/state`, plus
/// `omarchy/current/theme/colors.toml`.
pub fn omarchy_theme_path() -> PathBuf {
    dirs::state_dir()
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("omarchy/current/theme/colors.toml")
}

/// Parses the current Omarchy theme; `None` when absent or unparsable.
pub fn detect() -> Option<Theme> {
    detect_at(&omarchy_theme_path())
}

/// Parses the theme file at `path`; `None` when absent or unparsable.
pub fn detect_at(path: &Path) -> Option<Theme> {
    let table: toml::Table = std::fs::read_to_string(path).ok()?.parse().ok()?;
    let mut theme = Theme {
        mode: "dark".to_string(),
        colors: BTreeMap::new(),
    };

    for (key, value) in table {
        let Some(value) = value.as_str() else {
            continue;
        };

        if key == "mode" {
            theme.mode = value.to_string();
        } else {
            theme.colors.insert(key, value.to_string());
        }
    }

    Some(theme)
}

/// Maps Omarchy `colors.toml` keys onto GPUI Kit `ThemeConfig` dot-notation
/// color tokens. Pass the resulting map into a `ThemeConfig` (or serialize to
/// JSON and apply onto `gpui_kit::component::Theme` on the foreground thread).
/// Omarchy themes do not ship separate `border` / `input` tokens; derive those
/// from `foreground` and `background` when applying the theme, holding control
/// boundaries (`input`) to at least 3:1 contrast in both modes.
pub fn gpui_tokens(t: &Theme) -> BTreeMap<&'static str, String> {
    let mut out = BTreeMap::new();
    let get = |keys: &[&str]| -> Option<&str> {
        keys.iter()
            .find_map(|k| t.colors.get(*k).map(String::as_str))
    };

    if let Some(bg) = get(&["background"]) {
        out.insert("background", bg.to_string());
    }

    if let Some(chrome) = get(&["dark_background", "background"]) {
        out.insert("sidebar", chrome.to_string());
    }

    if let Some(raised) = get(&["lighter_background", "background"]) {
        out.insert("secondary", raised.to_string());
    }

    if let Some(fg) = get(&["foreground"]) {
        out.insert("foreground", fg.to_string());
    }

    if let Some(muted) = get(&["muted", "color8"]) {
        out.insert("muted.foreground", muted.to_string());
    }

    if let Some(sel) = get(&["selection", "selection_background"]) {
        out.insert("list.active", sel.to_string());
    }

    if let Some(accent) = get(&["accent"]) {
        out.insert("accent", accent.to_string());
        out.insert("primary.background", accent.to_string());
        out.insert("ring", accent.to_string());

        if let Some(on) = on_color(accent) {
            out.insert("primary.foreground", on.to_string());
        }
    }

    if let Some(ok) = get(&["green", "color2"]) {
        out.insert("success", ok.to_string());
    }

    if let Some(warn) = get(&["yellow", "color3"]) {
        out.insert("warning", warn.to_string());
    }

    if let Some(err) = get(&["red", "color1"]) {
        out.insert("danger", err.to_string());
    }

    if let Some(info) = get(&["blue", "color4"]) {
        out.insert("info", info.to_string());
    }

    out
}

/// `#000000` or `#ffffff`, whichever contrasts more with `hex` (`#rrggbb`);
/// `None` when `hex` is not that shape. Uses the WCAG relative luminance
/// with the 0.179 crossover, where black and white contrast equally.
pub fn on_color(hex: &str) -> Option<&'static str> {
    // The channel slices below index bytes, so a multi-byte character must
    // be refused here and not split there.
    if !is_hex6(hex) {
        return None;
    }

    let hex = &hex[1..];

    let channel = |i: usize| -> Option<f64> {
        let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).ok()?) / 255.0;

        Some(if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        })
    };
    let luminance = 0.2126 * channel(0)? + 0.7152 * channel(2)? + 0.0722 * channel(4)?;

    Some(if luminance > 0.179 {
        "#000000"
    } else {
        "#ffffff"
    })
}

/// Whether `value` is `#` followed by exactly six ASCII hex digits.
fn is_hex6(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Extracts the rounded 8-bit sRGB channels of `color`.
fn hsla_to_rgb8(color: Hsla) -> (u8, u8, u8) {
    let rgb = color.to_rgb();
    let byte = |c: f32| (f64::from(c) * 255.0).round().clamp(0.0, 255.0) as u8;

    (byte(rgb.r), byte(rgb.g), byte(rgb.b))
}

/// Mixes `a` and `b` per 0..=255 sRGB channel: `a * p + b * (1 - p)`,
/// rounded to the nearest whole number, with alpha 1.
fn mix(a: Hsla, p: f64, b: Hsla) -> Hsla {
    let (ar, ag, ab) = hsla_to_rgb8(a);
    let (br, bg, bb) = hsla_to_rgb8(b);
    let blend = |ca: u8, cb: u8| {
        let mixed = (f64::from(ca) * p + f64::from(cb) * (1.0 - p)).round() as u8;

        f32::from(mixed) / 255.0
    };

    Rgba {
        r: blend(ar, br),
        g: blend(ag, bg),
        b: blend(ab, bb),
        a: 1.0,
    }
    .into()
}

/// WCAG relative luminance of `color`.
fn relative_luminance(color: Hsla) -> f64 {
    let (r, g, b) = hsla_to_rgb8(color);
    let linear = |channel: u8| -> f64 {
        let c = f64::from(channel) / 255.0;

        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };

    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// WCAG contrast ratio between `a` and `b`.
fn contrast_ratio(a: Hsla, b: Hsla) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };

    (hi + 0.05) / (lo + 0.05)
}

/// Applies `theme` (when present) or the kit's default theme for `appearance`
/// onto GPUI Kit's global theme, deriving hairline `border` and 3:1 contrast
/// `input` edges and setting the 14 px font size and 8 px radius.
pub fn apply(theme: Option<&Theme>, appearance: WindowAppearance, cx: &mut App) {
    let mode = match theme {
        Some(t) if t.mode == "dark" => ThemeMode::Dark,
        Some(_) => ThemeMode::Light,
        None => ThemeMode::from(appearance),
    };
    let default_config = if mode.is_dark() {
        ThemeRegistry::global(cx).default_dark_theme().clone()
    } else {
        ThemeRegistry::global(cx).default_light_theme().clone()
    };
    let (config, list_active) = match theme {
        Some(t) => {
            let clean = Theme {
                mode: t.mode.clone(),
                colors: t
                    .colors
                    .iter()
                    .filter(|(_, v)| is_hex6(v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            };
            let tokens = gpui_tokens(&clean);
            let mut config = (*default_config).clone();

            config.mode = mode;

            for (key, value) in &tokens {
                let value = Some(SharedString::from(value.clone()));

                match *key {
                    "background" => config.colors.background = value,
                    "foreground" => config.colors.foreground = value,
                    "muted.foreground" => {
                        config.colors.muted_foreground = value;
                    }
                    "primary.background" => config.colors.primary = value,
                    "primary.foreground" => {
                        config.colors.primary_foreground = value;
                    }
                    "ring" => config.colors.ring = value,
                    "sidebar" => config.colors.sidebar = value,
                    "secondary" => config.colors.secondary = value,
                    "accent" => config.colors.accent = value,
                    "list.active" => config.colors.list_active = value,
                    "success" => config.colors.success = value,
                    "warning" => config.colors.warning = value,
                    "danger" => config.colors.danger = value,
                    "info" => config.colors.info = value,
                    other => {
                        debug_assert!(false, "unmapped gpui token: {other}");
                    }
                }
            }

            let list_active = tokens.get("list.active").cloned();

            (Rc::new(config), list_active)
        }
        None => (Rc::new((*default_config).clone()), None),
    };

    KitTheme::update(cx, |kit| {
        kit.apply_config(&config);

        if let Some(sel) = list_active
            && let Ok(color) = try_parse_color(&sel)
        {
            kit.list_active = color;
            kit.tokens.list_active = color.into();
        }

        let bg = kit.background;
        let fg = kit.foreground;
        let border = mix(fg, 0.14, bg);
        let mut input = mix(fg, 1.0, bg);

        for step in 1..=100 {
            let candidate = mix(fg, f64::from(step) / 100.0, bg);

            if contrast_ratio(candidate, bg) >= 3.0 {
                input = candidate;
                break;
            }
        }

        kit.border = border;
        kit.tokens.border = border.into();
        kit.input = input;
        kit.tokens.input = input.into();
        kit.font_size = px(14.);
        kit.radius = px(8.);
    });
}

/// Watches the current Omarchy theme; see [`watch_at`].
///
/// # Errors
///
/// Returns a [`notify::Error`] when the filesystem watcher cannot be started.
pub fn watch(on_change: impl Fn(Theme) + Send + 'static) -> notify::Result<Option<Watcher>> {
    watch_at(&omarchy_theme_path(), on_change)
}

/// Calls `on_change` whenever the theme at `path` changes.
///
/// Watches the theme directory and its parent, since Omarchy switches
/// themes by swapping the `theme` symlink in the parent. Returns `None`
/// when `path` does not exist.
///
/// # Errors
///
/// Returns a [`notify::Error`] when the theme directory cannot be resolved or
/// watched.
pub fn watch_at(
    path: &Path,
    on_change: impl Fn(Theme) + Send + 'static,
) -> notify::Result<Option<Watcher>> {
    if !path.exists() {
        return Ok(None);
    }

    let (Some(theme_dir), Some(current_dir)) =
        (path.parent(), path.parent().and_then(Path::parent))
    else {
        return Ok(None);
    };

    // Read before watching so a change during setup is not lost.
    let last = detect_at(path);
    let (tx, rx) = mpsc::channel();
    let event_tx = tx.clone();
    // The callback only signals: calling watch/unwatch from inside it deadlocks.
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !matches!(event.kind, EventKind::Access(_))
        {
            let _ = event_tx.send(Message::Changed);
        }
    })?;
    let resolved = theme_dir.canonicalize().map_err(notify::Error::io)?;

    watcher.watch(&resolved, RecursiveMode::NonRecursive)?;
    watcher.watch(current_dir, RecursiveMode::NonRecursive)?;

    let worker = Worker {
        path: path.to_path_buf(),
        watched: resolved,
        last,
        watcher,
        rx,
    };
    let handle = std::thread::spawn(move || worker.run(on_change));

    Ok(Some(Watcher {
        stop: tx,
        worker: Some(handle),
    }))
}

/// Signal sent from the filesystem watcher callback or [`Watcher::drop`] to
/// the background [`Worker`].
enum Message {
    /// A filesystem event arrived in a watched directory.
    Changed,
    /// The watcher was dropped and the worker should exit.
    Stop,
}

/// Stops watching when dropped.
pub struct Watcher {
    /// Channel to tell the worker thread to stop.
    stop: Sender<Message>,
    /// Join handle of the worker thread.
    worker: Option<JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.stop.send(Message::Stop);

        if let Some(worker) = self.worker.take() {
            // Dropped from inside `on_change`: the worker cannot join itself, so
            // it exits on the stop message once the callback returns.
            if worker.thread().id() != std::thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

/// Debounces watch events, follows symlink swaps, and reports theme changes.
struct Worker {
    /// Path to `colors.toml`.
    path: PathBuf,
    /// The resolved theme directory currently watched.
    watched: PathBuf,
    /// The last theme delivered to the callback.
    last: Option<Theme>,
    /// Owned here so dropping the worker stops the watches.
    watcher: notify::RecommendedWatcher,
    /// Incoming messages from notify and [`Watcher::drop`].
    rx: Receiver<Message>,
}

impl Worker {
    /// Runs the debounce loop until stopped or disconnected.
    fn run(mut self, on_change: impl Fn(Theme)) {
        loop {
            match self.rx.recv() {
                Ok(Message::Changed) => {}
                Ok(Message::Stop) | Err(_) => return,
            }

            // Debounce: swallow events for a fixed window, so a steady stream
            // of unrelated events cannot postpone the check forever.
            let deadline = Instant::now() + DEBOUNCE;

            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                match self.rx.recv_timeout(left) {
                    Ok(Message::Changed) => {}
                    Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => break,
                }
            }

            self.follow_symlink();

            if let Some(theme) = detect_at(&self.path)
                && self.last.as_ref() != Some(&theme)
            {
                self.last = Some(theme.clone());
                on_change(theme);
            }
        }
    }

    /// Re-attaches the watch when the `theme` symlink now points elsewhere.
    fn follow_symlink(&mut self) {
        let Some(dir) = self.path.parent().and_then(|d| d.canonicalize().ok()) else {
            return;
        };

        if dir == self.watched {
            return;
        }

        let _ = self.watcher.unwatch(&self.watched);

        match self.watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => self.watched = dir,
            Err(e) => tracing::warn!("watch {}: {e}", dir.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn colors(accent: &str) -> String {
        format!("mode = \"dark\"\naccent = \"{accent}\"\n")
    }

    /// Waits for a theme whose accent is `accent`; earlier ones are skipped.
    fn expect_accent(rx: &mpsc::Receiver<Theme>, accent: &str) {
        expect_accent_within(rx, accent, TIMEOUT);
    }

    /// Like [`expect_accent`] with an explicit time limit.
    fn expect_accent_within(rx: &mpsc::Receiver<Theme>, accent: &str, limit: Duration) {
        let deadline = Instant::now() + limit;

        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let theme = rx
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no theme with accent {accent} within {limit:?}"));

            if theme.colors.get("accent").map(String::as_str) == Some(accent) {
                return;
            }
        }
    }

    #[test]
    fn gpui_tokens_from_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colors.toml");

        std::fs::write(
            &path,
            "mode = \"dark\"\naccent = \"#CC785C\"\ndark_background = \"#141311\"\nbackground = \"#1b1a18\"\nsize = 3\n",
        )
        .unwrap();

        let theme = detect_at(&path).unwrap();

        assert_eq!(theme.colors.len(), 3, "non-string values are ignored");

        let tokens = gpui_tokens(&theme);

        assert_eq!(
            tokens.get("background").map(String::as_str),
            Some("#1b1a18")
        );
        assert_eq!(tokens.get("sidebar").map(String::as_str), Some("#141311"));
        assert_eq!(
            tokens.get("primary.background").map(String::as_str),
            Some("#CC785C")
        );
        assert_eq!(
            tokens.get("primary.foreground").map(String::as_str),
            Some("#000000")
        );
    }

    #[test]
    fn on_color_picks_black_for_light_accents() {
        assert_eq!(on_color("#CC785C"), Some("#000000"));
        assert_eq!(on_color("#1e66f5"), Some("#ffffff"));
        assert_eq!(on_color("#f9e2af"), Some("#000000"));
        assert_eq!(on_color("#000000"), Some("#ffffff"));
        assert_eq!(on_color("#ffffff"), Some("#000000"));
        assert_eq!(on_color("CC785C"), None);
        assert_eq!(on_color("#fff"), None);
        assert_eq!(on_color("#zzzzzz"), None);
        // Six bytes after `#`, but not six ASCII characters.
        assert_eq!(on_color("#a\u{e9}\u{e9}a"), None);
    }

    #[test]
    fn detect_none_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("omarchy/current/theme/colors.toml");

        assert_eq!(detect_at(&path), None);
        assert!(watch_at(&path, |_| {}).unwrap().is_none());
    }

    /// `themes/a` with accent #111111 and `current/theme -> ../themes/a`.
    #[cfg(unix)]
    fn omarchy_layout(root: &Path) -> PathBuf {
        let themes = root.join("themes");
        let current = root.join("current");

        std::fs::create_dir_all(themes.join("a")).unwrap();
        std::fs::create_dir_all(themes.join("b")).unwrap();
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(themes.join("a/colors.toml"), colors("#111111")).unwrap();
        std::fs::write(themes.join("b/colors.toml"), colors("#333333")).unwrap();
        std::os::unix::fs::symlink("../themes/a", current.join("theme")).unwrap();

        current.join("theme/colors.toml")
    }

    #[cfg(unix)]
    #[test]
    fn watch_fires_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = omarchy_layout(dir.path());
        let (tx, rx) = mpsc::channel();
        let _watcher = watch_at(&path, move |t| {
            let _ = tx.send(t);
        })
        .unwrap()
        .expect("theme exists");

        std::fs::write(dir.path().join("themes/a/colors.toml"), colors("#222222")).unwrap();
        expect_accent(&rx, "#222222");
    }

    #[cfg(unix)]
    #[test]
    fn watch_follows_symlink_swap() {
        let dir = tempfile::tempdir().unwrap();
        let path = omarchy_layout(dir.path());
        let (tx, rx) = mpsc::channel();
        let _watcher = watch_at(&path, move |t| {
            let _ = tx.send(t);
        })
        .unwrap()
        .expect("theme exists");

        let current = dir.path().join("current");

        std::os::unix::fs::symlink("../themes/b", current.join("theme.tmp")).unwrap();
        std::fs::rename(current.join("theme.tmp"), current.join("theme")).unwrap();
        expect_accent(&rx, "#333333");

        std::fs::write(dir.path().join("themes/b/colors.toml"), colors("#444444")).unwrap();
        expect_accent(&rx, "#444444");
    }

    #[cfg(unix)]
    #[test]
    fn watch_survives_continuous_unrelated_events() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = omarchy_layout(dir.path());
        let (tx, rx) = mpsc::channel();
        let _watcher = watch_at(&path, move |t| {
            let _ = tx.send(t);
        })
        .unwrap()
        .expect("theme exists");

        let running = Arc::new(AtomicBool::new(true));
        let noise = {
            let running = Arc::clone(&running);
            let file = dir.path().join("current/noise");

            std::thread::spawn(move || {
                while running.load(Ordering::Relaxed) {
                    std::fs::write(&file, "x").unwrap();
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        };

        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(dir.path().join("themes/a/colors.toml"), colors("#222222")).unwrap();

        let started = Instant::now();
        let seen = std::panic::catch_unwind(|| {
            expect_accent_within(&rx, "#222222", Duration::from_millis(1500));
        });

        running.store(false, Ordering::Relaxed);
        noise.join().unwrap();

        assert!(
            seen.is_ok(),
            "no update within {:?} while unrelated events kept arriving",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn dropping_watcher_inside_callback_does_not_panic() {
        use std::sync::{Arc, Mutex};

        let dir = tempfile::tempdir().unwrap();
        let path = omarchy_layout(dir.path());
        let slot: Arc<Mutex<Option<Watcher>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel();
        let callback_slot = Arc::clone(&slot);
        let watcher = watch_at(&path, move |_| {
            let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(callback_slot.lock().unwrap().take());
            }));
            let _ = tx.send(dropped.is_ok());
        })
        .unwrap()
        .expect("theme exists");

        *slot.lock().unwrap() = Some(watcher);
        std::fs::write(dir.path().join("themes/a/colors.toml"), colors("#222222")).unwrap();

        assert_eq!(
            rx.recv_timeout(TIMEOUT),
            Ok(true),
            "dropping the watcher inside its callback panicked"
        );
        assert!(slot.lock().unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn dropping_watcher_stops_callbacks() {
        let dir = tempfile::tempdir().unwrap();
        let path = omarchy_layout(dir.path());
        let (tx, rx) = mpsc::channel();
        let watcher = watch_at(&path, move |t| {
            let _ = tx.send(t);
        })
        .unwrap()
        .expect("theme exists");

        drop(watcher);
        std::fs::write(dir.path().join("themes/a/colors.toml"), colors("#222222")).unwrap();

        assert_eq!(
            rx.recv_timeout(Duration::from_millis(600)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
