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
/// color tokens. Pass the resulting map into a `ThemeConfig` (or apply onto
/// `gpui_kit::component::Theme` on the foreground thread).
///
/// GPUI Kit's `accent` token is a subtle hover surface fill, not the vivid
/// brand color; the brand color maps to `primary.background`, `ring`, and
/// `sidebar.primary.background`. Omarchy themes do not ship separate `border`
/// or `input` tokens; those are derived from `foreground` and `background`
/// when applying the theme, holding control boundaries (`input`) to at least
/// 3:1 contrast in both modes.
pub fn gpui_tokens(t: &Theme) -> BTreeMap<&'static str, String> {
    let mut out = BTreeMap::new();
    let get = |keys: &[&str]| -> Option<&str> {
        keys.iter()
            .find_map(|k| t.colors.get(*k).map(String::as_str))
    };

    if let Some(bg) = get(&["background"]) {
        out.insert("background", bg.to_string());
    }

    if let Some(chrome) = get(&["dark_background", "darker_background", "background"]) {
        out.insert("sidebar", chrome.to_string());
    }

    if let Some(raised) = get(&["lighter_background", "background"]) {
        out.insert("secondary", raised.to_string());
        out.insert("popover", raised.to_string());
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
        out.insert("primary.background", accent.to_string());
        out.insert("ring", accent.to_string());
        out.insert("sidebar.primary.background", accent.to_string());

        if let Some(on) = on_color(accent) {
            out.insert("primary.foreground", on.to_string());
            out.insert("sidebar.primary.foreground", on.to_string());
        }
    }

    if let Some(link) = get(&["blue", "color4", "accent"]) {
        out.insert("link", link.to_string());
    }

    if let Some(ok) = get(&["green", "color2"]) {
        out.insert("success", ok.to_string());
        if let Some(on) = on_color(ok) {
            out.insert("success.foreground", on.to_string());
        }
    }

    if let Some(warn) = get(&["yellow", "orange", "color3"]) {
        out.insert("warning", warn.to_string());
        if let Some(on) = on_color(warn) {
            out.insert("warning.foreground", on.to_string());
        }
    }

    if let Some(err) = get(&["red", "color1"]) {
        out.insert("danger", err.to_string());
        if let Some(on) = on_color(err) {
            out.insert("danger.foreground", on.to_string());
        }
    }

    if let Some(info) = get(&["blue", "color4"]) {
        out.insert("info", info.to_string());
        if let Some(on) = on_color(info) {
            out.insert("info.foreground", on.to_string());
        }
    }

    if let Some(c1) = get(&["blue", "color4"]) {
        out.insert("chart.1", c1.to_string());
    }

    if let Some(c2) = get(&["cyan", "color6"]) {
        out.insert("chart.2", c2.to_string());
    }

    if let Some(c3) = get(&["green", "color2"]) {
        out.insert("chart.3", c3.to_string());
    }

    if let Some(c4) = get(&["magenta", "color5"]) {
        out.insert("chart.4", c4.to_string());
    }

    if let Some(c5) = get(&["yellow", "color3"]) {
        out.insert("chart.5", c5.to_string());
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
pub fn mix_hsla(a: Hsla, p: f64, b: Hsla) -> Hsla {
    let p = p.clamp(0.0, 1.0);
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

/// Adjusts `fg` toward the highest-min-contrast monochrome ink (`black` or
/// `white`) across `surfaces` in 50 bounded 2% increments until its WCAG
/// contrast ratio against every surface in `surfaces` is at least `target`.
///
/// Returns `fg` unchanged when `surfaces` is empty, `target <= 1.0`, `target`
/// is NaN, or `fg` already satisfies `target` on every surface. Achieves
/// `>= target` on every feasible surface set where `black` or `white` clears
/// `target`, and returns that ink when no candidate can reach `target` across
/// mutually incompatible surfaces (such as `[black, white]`).
pub fn ensure_contrast_on(fg: Hsla, surfaces: &[Hsla], target: f64) -> Hsla {
    if surfaces.is_empty()
        || target <= 1.0
        || target.is_nan()
        || surfaces.iter().all(|&s| contrast_ratio(fg, s) >= target)
    {
        return fg;
    }

    let black = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 1.0,
    };
    let white = Hsla {
        h: 0.0,
        s: 0.0,
        l: 1.0,
        a: 1.0,
    };
    let min_contrast = |ink: Hsla| {
        surfaces
            .iter()
            .map(|&s| contrast_ratio(ink, s))
            .fold(f64::INFINITY, f64::min)
    };
    let ink = if min_contrast(black) > min_contrast(white) {
        black
    } else {
        white
    };

    for step in 1..=50 {
        let candidate = mix_hsla(ink, f64::from(step) * 0.02, fg);

        if surfaces
            .iter()
            .all(|&s| contrast_ratio(candidate, s) >= target)
        {
            return candidate;
        }
    }

    ink
}

/// Adjusts `fg` toward `on_hsla(bg)` in 2% steps until its WCAG contrast ratio
/// against `bg` is at least `target`. Returns `fg` unchanged when
/// `target <= 1.0`, `target` is NaN, or `fg` already satisfies `target`.
pub fn ensure_contrast(fg: Hsla, bg: Hsla, target: f64) -> Hsla {
    ensure_contrast_on(fg, &[bg], target)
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

/// Black or white ink, whichever contrasts more with `bg` by WCAG relative
/// luminance (delegating to [`on_color`]).
pub fn on_hsla(bg: Hsla) -> Hsla {
    let (r, g, b) = hsla_to_rgb8(bg);
    let hex = format!("#{r:02x}{g:02x}{b:02x}");

    match on_color(&hex) {
        Some("#000000") => Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: 1.0,
        },
        _ => Hsla {
            h: 0.0,
            s: 0.0,
            l: 1.0,
            a: 1.0,
        },
    }
}

/// WCAG contrast ratio between `a` and `b`.
pub fn contrast_ratio(a: Hsla, b: Hsla) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };

    (hi + 0.05) / (lo + 0.05)
}

/// Base ANSI hue overrides parsed from an Omarchy theme.
///
/// `ThemeConfigColors`'s `base.*` fields are private in `gpui-component 0.11`,
/// so these hues are applied directly onto `kit` and `kit.tokens` inside
/// [`apply`].
#[derive(Default)]
struct BaseHues {
    red: Option<Hsla>,
    green: Option<Hsla>,
    blue: Option<Hsla>,
    yellow: Option<Hsla>,
    magenta: Option<Hsla>,
    cyan: Option<Hsla>,
}

impl BaseHues {
    fn from_theme(t: &Theme) -> Self {
        let parse = |keys: &[&str]| -> Option<Hsla> {
            keys.iter()
                .find_map(|k| t.colors.get(*k))
                .and_then(|hex| try_parse_color(hex).ok())
        };

        Self {
            red: parse(&["red", "color1"]),
            green: parse(&["green", "color2"]),
            blue: parse(&["blue", "color4"]),
            yellow: parse(&["yellow", "color3"]),
            magenta: parse(&["magenta", "color5"]),
            cyan: parse(&["cyan", "color6"]),
        }
    }
}

/// Applies `theme` (when present) or the kit's default theme for `appearance`
/// onto GPUI Kit's global theme, mapping the full semantic palette, ensuring
/// 3-step surface elevation, WCAG link contrast, hairline `border`, 3:1
/// `input` edges, and 14 px font size / 8 px radius.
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
    let is_custom = theme.is_some();
    let (config, list_active, base_hues) = match theme {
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
            let base_hues = BaseHues::from_theme(&clean);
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
                    "sidebar.primary.background" => {
                        config.colors.sidebar_primary = value;
                    }
                    "sidebar.primary.foreground" => {
                        config.colors.sidebar_primary_foreground = value;
                    }
                    "secondary" => config.colors.secondary = value,
                    "popover" => config.colors.popover = value,
                    "list.active" => config.colors.list_active = value,
                    "link" => config.colors.link = value,
                    "success" => config.colors.success = value,
                    "success.foreground" => {
                        config.colors.success_foreground = value;
                    }
                    "warning" => config.colors.warning = value,
                    "warning.foreground" => {
                        config.colors.warning_foreground = value;
                    }
                    "danger" => config.colors.danger = value,
                    "danger.foreground" => {
                        config.colors.danger_foreground = value;
                    }
                    "info" => config.colors.info = value,
                    "info.foreground" => {
                        config.colors.info_foreground = value;
                    }
                    "chart.1" => config.colors.chart_1 = value,
                    "chart.2" => config.colors.chart_2 = value,
                    "chart.3" => config.colors.chart_3 = value,
                    "chart.4" => config.colors.chart_4 = value,
                    "chart.5" => config.colors.chart_5 = value,
                    other => {
                        debug_assert!(false, "unmapped gpui token: {other}");
                    }
                }
            }

            let list_active = tokens.get("list.active").cloned();

            (Rc::new(config), list_active, base_hues)
        }
        None => (
            Rc::new((*default_config).clone()),
            None,
            BaseHues::default(),
        ),
    };

    KitTheme::update(cx, |kit| {
        kit.apply_config(&config);

        if let Some(c) = base_hues.red {
            kit.red = c;
            kit.tokens.red = c.into();
        }
        if let Some(c) = base_hues.green {
            kit.green = c;
            kit.tokens.green = c.into();
        }
        if let Some(c) = base_hues.blue {
            kit.blue = c;
            kit.tokens.blue = c.into();
        }
        if let Some(c) = base_hues.yellow {
            kit.yellow = c;
            kit.tokens.yellow = c.into();
        }
        if let Some(c) = base_hues.magenta {
            kit.magenta = c;
            kit.tokens.magenta = c.into();
        }
        if let Some(c) = base_hues.cyan {
            kit.cyan = c;
            kit.tokens.cyan = c.into();
        }

        let bg = kit.background;
        let fg = kit.foreground;
        let black = Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: 1.0,
        };
        let white = Hsla {
            h: 0.0,
            s: 0.0,
            l: 1.0,
            a: 1.0,
        };

        // 3-step surface hierarchy: ensure sidebar (recessed chrome) and
        // secondary (raised surface) step visibly off background.
        if kit.sidebar == bg {
            let target = if kit.is_dark() { black } else { fg };
            let candidate = mix_hsla(target, 0.04, bg);
            let sidebar = if candidate != bg {
                candidate
            } else {
                mix_hsla(on_hsla(bg), 0.04, bg)
            };

            kit.sidebar = sidebar;
            kit.tokens.sidebar = sidebar.into();
        }

        if kit.secondary == bg {
            let candidate = if kit.is_dark() {
                mix_hsla(fg, 0.06, bg)
            } else {
                let lighter = mix_hsla(white, 0.06, bg);

                if lighter != bg {
                    lighter
                } else {
                    mix_hsla(fg, 0.06, bg)
                }
            };
            let secondary = if candidate != bg {
                candidate
            } else {
                mix_hsla(on_hsla(bg), 0.06, bg)
            };

            kit.secondary = secondary;
            kit.tokens.secondary = secondary.into();
        }

        if kit.popover == bg {
            kit.popover = kit.secondary;
            kit.tokens.popover = kit.secondary.into();
        }

        if is_custom {
            let muted = mix_hsla(fg, 0.08, bg);

            kit.muted = muted;
            kit.tokens.muted = muted.into();
            kit.skeleton = muted;
            kit.tokens.skeleton = muted.into();

            // GPUI Kit `accent` is a subtle hover surface fill, not the vivid
            // brand color.
            let hover = mix_hsla(fg, 0.08, bg);

            kit.accent = hover;
            kit.tokens.accent = hover.into();
            kit.accent_foreground = fg;
            kit.tokens.accent_foreground = fg.into();
            kit.list_hover = hover;
            kit.tokens.list_hover = hover.into();
            kit.table_hover = hover;
            kit.tokens.table_hover = hover.into();
            kit.sidebar_accent = hover;
            kit.tokens.sidebar_accent = hover.into();
            kit.sidebar_accent_foreground = fg;
            kit.tokens.sidebar_accent_foreground = fg.into();
            kit.sidebar_foreground = fg;
            kit.tokens.sidebar_foreground = fg.into();
            kit.secondary_foreground = fg;
            kit.tokens.secondary_foreground = fg.into();
            kit.popover_foreground = fg;
            kit.tokens.popover_foreground = fg.into();

            let active = match list_active.and_then(|sel| try_parse_color(&sel).ok()) {
                Some(color) if contrast_ratio(color, bg) > 2.0 => mix_hsla(color, 0.22, bg),
                Some(color) => color,
                None => mix_hsla(kit.primary, 0.14, bg),
            };

            kit.list_active = active;
            kit.tokens.list_active = active.into();
        }

        let muted_ink = ensure_contrast_on(
            kit.muted_foreground,
            &[bg, kit.sidebar, kit.secondary, kit.popover, kit.list_hover],
            4.5,
        );

        kit.muted_foreground = muted_ink;
        kit.tokens.muted_foreground = muted_ink.into();

        let link = ensure_contrast_on(kit.link, &[bg, kit.secondary], 4.5);

        kit.link = link;
        kit.tokens.link = link.into();
        kit.link_active = link;
        kit.tokens.link_active = link.into();
        kit.link_hover = link;
        kit.tokens.link_hover = link.into();

        let border = mix_hsla(fg, 0.14, bg);
        let mut input = mix_hsla(fg, 1.0, bg);

        for step in 1..=100 {
            let candidate = mix_hsla(fg, f64::from(step) / 100.0, bg);

            if contrast_ratio(candidate, bg) >= 3.0 {
                input = candidate;
                break;
            }
        }

        kit.border = border;
        kit.tokens.border = border.into();
        kit.sidebar_border = border;
        kit.tokens.sidebar_border = border.into();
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

    mod theme_and_chromaticity_primitives {
        use gpui_kit::{TestAppContext, component::ActiveTheme as _};

        use super::*;

        fn theme_with(mode: &str, pairs: &[(&str, &str)]) -> Theme {
            Theme {
                mode: mode.to_string(),
                colors: pairs
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect(),
            }
        }

        #[test]
        fn gpui_tokens_maps_semantic_palette_without_vivid_accent() {
            let t = theme_with(
                "dark",
                &[
                    ("background", "#1A1915"),
                    ("darker_background", "#141311"),
                    ("lighter_background", "#211F1A"),
                    ("foreground", "#ECE9E1"),
                    ("muted", "#9A958A"),
                    ("selection", "#3B372E"),
                    ("accent", "#CC785C"),
                    ("red", "#D65D0E"),
                    ("green", "#98971A"),
                    ("blue", "#458588"),
                    ("yellow", "#D79921"),
                    ("magenta", "#B16286"),
                    ("cyan", "#689D6A"),
                ],
            );

            let tokens = gpui_tokens(&t);

            assert_eq!(
                tokens.get("accent"),
                None,
                "vivid brand color must not be mapped to hover surface token `accent`"
            );
            assert_eq!(
                tokens.get("primary.background").map(String::as_str),
                Some("#CC785C")
            );
            assert_eq!(
                tokens.get("primary.foreground").map(String::as_str),
                Some("#000000")
            );
            assert_eq!(
                tokens.get("sidebar.primary.background").map(String::as_str),
                Some("#CC785C")
            );
            assert_eq!(
                tokens.get("sidebar.primary.foreground").map(String::as_str),
                Some("#000000")
            );
            assert_eq!(tokens.get("ring").map(String::as_str), Some("#CC785C"));
            assert_eq!(tokens.get("sidebar").map(String::as_str), Some("#141311"));
            assert_eq!(tokens.get("secondary").map(String::as_str), Some("#211F1A"));
            assert_eq!(tokens.get("popover").map(String::as_str), Some("#211F1A"));
            assert_eq!(tokens.get("link").map(String::as_str), Some("#458588"));
            assert_eq!(tokens.get("success").map(String::as_str), Some("#98971A"));
            assert_eq!(
                tokens.get("success.foreground").map(String::as_str),
                on_color("#98971A")
            );
            assert_eq!(tokens.get("warning").map(String::as_str), Some("#D79921"));
            assert_eq!(
                tokens.get("warning.foreground").map(String::as_str),
                on_color("#D79921")
            );
            assert_eq!(tokens.get("danger").map(String::as_str), Some("#D65D0E"));
            assert_eq!(
                tokens.get("danger.foreground").map(String::as_str),
                on_color("#D65D0E")
            );
            assert_eq!(tokens.get("info").map(String::as_str), Some("#458588"));
            assert_eq!(
                tokens.get("info.foreground").map(String::as_str),
                on_color("#458588")
            );
            assert_eq!(tokens.get("chart.1").map(String::as_str), Some("#458588"));
            assert_eq!(tokens.get("chart.2").map(String::as_str), Some("#689D6A"));
            assert_eq!(tokens.get("chart.3").map(String::as_str), Some("#98971A"));
            assert_eq!(tokens.get("chart.4").map(String::as_str), Some("#B16286"));
            assert_eq!(tokens.get("chart.5").map(String::as_str), Some("#D79921"));
        }

        #[gpui_kit::test]
        fn apply_enforces_elevation_base_hues_and_contrast(cx: &mut TestAppContext) {
            let dark_omarchy = theme_with(
                "dark",
                &[
                    ("background", "#1A1915"),
                    ("foreground", "#ECE9E1"),
                    ("accent", "#CC785C"),
                    ("red", "#D65D0E"),
                    ("green", "#98971A"),
                    ("blue", "#2B50A8"),
                    ("yellow", "#D79921"),
                    ("magenta", "#B16286"),
                    ("cyan", "#689D6A"),
                ],
            );
            let light_latte = theme_with(
                "light",
                &[
                    ("background", "#EFF1F5"),
                    ("foreground", "#4C4F69"),
                    ("muted", "#B7B5AC"),
                    ("accent", "#1E66F5"),
                    ("red", "#D20F39"),
                    ("green", "#40A02B"),
                    ("blue", "#1E66F5"),
                    ("yellow", "#DF8E1D"),
                    ("magenta", "#8839EF"),
                    ("cyan", "#179299"),
                ],
            );
            let minimal_dark = theme_with(
                "dark",
                &[("background", "#1A1915"), ("foreground", "#ECE9E1")],
            );
            let minimal_light = theme_with(
                "light",
                &[("background", "#EFF1F5"), ("foreground", "#4C4F69")],
            );

            cx.update(|cx| {
                gpui_kit::init(cx);

                for (name, sample, appearance, check_hues) in [
                    ("omarchy-dark", &dark_omarchy, WindowAppearance::Dark, true),
                    (
                        "catppuccin-latte",
                        &light_latte,
                        WindowAppearance::Light,
                        true,
                    ),
                    ("minimal-dark", &minimal_dark, WindowAppearance::Dark, false),
                    (
                        "minimal-light",
                        &minimal_light,
                        WindowAppearance::Light,
                        false,
                    ),
                ] {
                    apply(Some(sample), appearance, cx);
                    let kit = cx.theme();

                    assert_ne!(
                        kit.sidebar, kit.background,
                        "{name}: sidebar must step off background"
                    );
                    assert_ne!(
                        kit.secondary, kit.background,
                        "{name}: secondary must step off background"
                    );
                    assert_ne!(
                        kit.popover, kit.background,
                        "{name}: popover must step off background"
                    );
                    assert_ne!(
                        kit.accent, kit.primary,
                        "{name}: hover fill `accent` must remain distinct from `primary`"
                    );

                    for surface in [kit.background, kit.sidebar, kit.secondary, kit.list_hover] {
                        assert!(
                            contrast_ratio(kit.muted_foreground, surface) >= 4.5,
                            "{name}"
                        );
                    }

                    let link_on_bg = contrast_ratio(kit.link, kit.background);
                    let link_on_sec = contrast_ratio(kit.link, kit.secondary);
                    assert!(
                        link_on_bg >= 4.5,
                        "{name}: link contrast on background is {link_on_bg:.2} (< 4.5)"
                    );
                    assert!(
                        link_on_sec >= 4.5,
                        "{name}: link contrast on secondary is {link_on_sec:.2} (< 4.5)"
                    );

                    let input_ratio = contrast_ratio(kit.input, kit.background);
                    assert!(
                        input_ratio >= 3.0,
                        "{name}: input boundary contrast is {input_ratio:.2} (< 3.0)"
                    );

                    if check_hues {
                        assert_eq!(
                            kit.red,
                            try_parse_color(&sample.colors["red"]).unwrap(),
                            "{name}: base red hue"
                        );
                        assert_eq!(
                            kit.green,
                            try_parse_color(&sample.colors["green"]).unwrap(),
                            "{name}: base green hue"
                        );
                        assert_eq!(
                            kit.blue,
                            try_parse_color(&sample.colors["blue"]).unwrap(),
                            "{name}: base blue hue"
                        );
                        assert_eq!(
                            kit.yellow,
                            try_parse_color(&sample.colors["yellow"]).unwrap(),
                            "{name}: base yellow hue"
                        );
                        assert_eq!(
                            kit.magenta,
                            try_parse_color(&sample.colors["magenta"]).unwrap(),
                            "{name}: base magenta hue"
                        );
                        assert_eq!(
                            kit.cyan,
                            try_parse_color(&sample.colors["cyan"]).unwrap(),
                            "{name}: base cyan hue"
                        );
                    }
                }
            });
        }
    }
}
