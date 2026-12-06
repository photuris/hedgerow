//! Pure display helpers: times, labels, glyphs, and colours.
//!
//! Local-time helpers take unix timestamps and use [`chrono::Local`], so the
//! results follow the machine's time zone.

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use gpui_kit::Hsla;
#[cfg(test)]
use gpui_kit::Rgba;
use hedgerow_core::model::{DeliveryStatus, Message};

use crate::theme;

/// Seconds in a day.
const DAY_SECS: i64 = 86_400;

/// How far before `received_at` a sender clock may lie and still be trusted.
const SENDER_TS_PAST_SECS: i64 = 7 * DAY_SECS;

/// How far after `received_at` a sender clock may lie and still be trusted.
const SENDER_TS_FUTURE_SECS: i64 = 300;

/// Battery voltage that reads as 0 %.
const BATTERY_EMPTY_MV: u16 = 3300;

/// Battery voltage that reads as 100 %.
const BATTERY_FULL_MV: u16 = 4200;

/// Sender label lightness in light mode (percent) and chroma.
#[cfg(test)]
const NAME_LIGHT: (u8, f64) = (48, 0.08);

/// Sender label lightness in dark mode (percent) and chroma.
#[cfg(test)]
const NAME_DARK: (u8, f64) = (78, 0.11);

/// Bubble tint colour (percent lightness, chroma).
#[cfg(test)]
const TINT: (u8, f64) = (70, 0.11);

/// Share of [`TINT`] mixed into the raised surface (percent).
#[cfg(test)]
const TINT_MIX: u8 = 20;

/// A colour as three channels, in whatever space the caller says.
#[cfg(test)]
type Rgb = [f64; 3];

/// Sender label and bubble background colours for an incoming channel message.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NameColors {
    /// Colour for the sender name label.
    pub name: Hsla,
    /// Tinted bubble background mixed into the raised surface.
    pub tint: Hsla,
}

/// Tinted fill, hairline border, and WCAG-verified foreground for a semantic
/// pill or monogram badge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillColors {
    /// Tinted background mixed into the host surface.
    pub bg: Hsla,
    /// Hairline border mixed into the host surface.
    pub border: Hsla,
    /// Foreground ink verified to meet WCAG 4.5:1 contrast against `bg`.
    pub fg: Hsla,
}

/// Theme-harmonized sender name, bubble tint, and hairline border colours for
/// an incoming channel message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BubbleColors {
    /// Sender name colour verified to meet WCAG 4.5:1 contrast against the chat
    /// background.
    pub name: Hsla,
    /// Tinted bubble surface guaranteed to preserve WCAG 4.5:1 body text
    /// contrast whenever the unmodified raised surface is feasible.
    pub tint: Hsla,
    /// Subtle hairline border mixed into the raised surface.
    pub border: Hsla,
}

/// Decodes a gamma-encoded sRGB channel to linear light.
#[cfg(test)]
fn decode(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Encodes a linear-light sRGB channel to gamma-encoded sRGB, clamped to `0..=1`.
#[cfg(test)]
fn encode(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);

    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Linear-light channels of gamma-encoded ones.
#[cfg(test)]
fn linear(encoded: Rgb) -> Rgb {
    encoded.map(decode)
}

/// Linear sRGB to OKLab (Ottosson).
#[cfg(test)]
fn to_oklab([r, g, b]: Rgb) -> Rgb {
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();

    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

/// OKLab to linear sRGB (Ottosson), without any clamping.
#[cfg(test)]
fn from_oklab([lightness, a, b]: Rgb) -> Rgb {
    let l = (lightness + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m = (lightness - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (lightness - 0.0894841775 * a - 1.2914855480 * b).powi(3);

    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
}

/// `oklch(lightness% chroma hue)` as OKLab.
#[cfg(test)]
fn oklch((lightness, chroma): (u8, f64), hue: u16) -> Rgb {
    let radians = f64::from(hue).to_radians();

    [
        f64::from(lightness) / 100.0,
        chroma * radians.cos(),
        chroma * radians.sin(),
    ]
}

/// Converts a linear sRGB triple to an opaque GPUI [`Hsla`] colour.
#[cfg(test)]
fn linear_to_hsla(channels: Rgb) -> Hsla {
    let [r, g, b] = channels.map(|c| encode(c) as f32);

    Rgba { r, g, b, a: 1.0 }.into()
}

/// Converts a GPUI [`Hsla`] colour to linear sRGB channels.
#[cfg(test)]
fn hsla_to_linear(color: Hsla) -> Rgb {
    let rgb = color.to_rgb();

    linear([f64::from(rgb.r), f64::from(rgb.g), f64::from(rgb.b)])
}

/// `ts` as a local date and time (the epoch when out of range).
fn local(ts: i64) -> DateTime<Local> {
    Local.timestamp_opt(ts, 0).single().unwrap_or_default()
}

/// The local calendar day of `ts`.
pub fn local_date(ts: i64) -> NaiveDate {
    local(ts).date_naive()
}

/// Age of `ts` as seen at `now`: "now", "5m", "3h", a weekday within 7 days,
/// else a date such as "13 Oct".
pub fn relative_time(now: i64, ts: i64) -> String {
    let age = now - ts;

    if age < 60 {
        return "now".to_string();
    }

    if age < 3600 {
        return format!("{}m", age / 60);
    }

    if age < DAY_SECS {
        return format!("{}h", age / 3600);
    }

    if age < 7 * DAY_SECS {
        return local(ts).format("%a").to_string();
    }

    local(ts).format("%-d %b").to_string()
}

/// Day separator text: "Today", "Yesterday", else "Mon 13 Oct".
pub fn day_label(now: i64, ts: i64) -> String {
    let today = local_date(now);
    let day = local_date(ts);

    if day == today {
        return "Today".to_string();
    }

    if today.pred_opt() == Some(day) {
        return "Yesterday".to_string();
    }

    day.format("%a %-d %b").to_string()
}

/// Local wall-clock time of `ts` as `HH:MM`.
pub fn clock(ts: i64) -> String {
    local(ts).format("%H:%M").to_string()
}

/// The glyph shown beside an outgoing message's time.
pub fn status_glyph(status: DeliveryStatus) -> &'static str {
    match status {
        DeliveryStatus::Pending => "◷",
        DeliveryStatus::Sent => "✓",
        DeliveryStatus::Delivered => "✓✓",
        DeliveryStatus::Failed => "!",
        DeliveryStatus::Received => "",
    }
}

/// Route length as text: "Flood" for -1, "Direct" for 0, else "n hop(s)".
pub fn path_label(path_len: i8) -> String {
    match path_len {
        ..0 => "Flood".to_string(),
        0 => "Direct".to_string(),
        1 => "1 hop".to_string(),
        n => format!("{n} hops"),
    }
}

/// Deterministic palette index in `0..len` for `name` using a 32-bit FNV-1a
/// hash of its UTF-8 bytes; returns `0` when `len == 0`.
pub fn palette_index(name: &str, len: usize) -> usize {
    if len == 0 {
        return 0;
    }

    let hash = name.as_bytes().iter().fold(0x811c_9dc5_u32, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });

    (hash as usize) % len
}

/// One- or two-character monogram initials for `name`.
///
/// Trims whitespace and returns `"?"` when empty. For two or more whitespace-
/// separated words, takes the first Unicode scalar of each of the first two
/// words uppercased. For a single word, strips leading `#` characters (keeping
/// `"#"` when nothing remains) and takes up to two Unicode scalars uppercased.
pub fn initials(name: &str) -> String {
    let mut words = name.split_whitespace();
    let Some(first) = words.next() else {
        return "?".to_string();
    };

    if let Some(second) = words.next() {
        let mut out = String::new();

        if let Some(c) = first.chars().next() {
            out.extend(c.to_uppercase());
        }

        if let Some(c) = second.chars().next() {
            out.extend(c.to_uppercase());
        }

        return out;
    }

    let stripped = first.trim_start_matches('#');
    let source = if stripped.is_empty() { "#" } else { stripped };
    let mut out = String::new();

    for c in source.chars().take(2) {
        out.extend(c.to_uppercase());
    }

    out
}

/// Computes tinted background, border, and contrast-verified foreground ink for
/// a semantic pill or badge placed on `surface`.
pub fn pill_colors(accent: Hsla, surface: Hsla) -> PillColors {
    let bg = theme::mix_hsla(accent, 0.14, surface);
    let border = theme::mix_hsla(accent, 0.32, surface);
    let fg = theme::ensure_contrast(accent, bg, 4.5);

    PillColors { bg, border, fg }
}

/// Computes theme-harmonized sender label, bubble tint, and border colours for
/// `name` from a 6-hue semantic palette.
///
/// Steps through fixed tint strengths down to `0.0` until body ink `fg` clears
/// WCAG 4.5:1 contrast against the tinted surface; when even the unmodified
/// `raised` surface fails contrast, terminates cleanly and returns `raised`.
#[allow(
    dead_code,
    reason = "shared colour primitive for channel message bubbles"
)]
pub fn sender_bubble_colors(
    name: &str,
    palette: &[Hsla; 6],
    bg: Hsla,
    raised: Hsla,
    fg: Hsla,
) -> BubbleColors {
    const TINT_STEPS: [f64; 7] = [0.12, 0.10, 0.08, 0.06, 0.04, 0.02, 0.0];

    let accent = palette[palette_index(name, palette.len())];
    let name_color = theme::ensure_contrast(accent, bg, 4.5);
    let mut tint = raised;

    for p in TINT_STEPS {
        let candidate = theme::mix_hsla(accent, p, raised);

        if theme::contrast_ratio(fg, candidate) >= 4.5 {
            tint = candidate;
            break;
        }
    }

    let border = theme::mix_hsla(accent, 0.28, raised);

    BubbleColors {
        name: name_color,
        tint,
        border,
    }
}

/// A stable hue (0..360) for `name`, from a 32-bit FNV-1a hash.
#[cfg(test)]
pub fn name_hue(name: &str) -> u16 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });

    u16::try_from(hash % 360).unwrap_or(0)
}

/// Sender label and bubble background colours for an incoming channel message
/// sent by `name`.
///
/// `name` switches between [`NAME_LIGHT`] and [`NAME_DARK`] according to the
/// active theme's `dark` mode, and `tint` mixes [`TINT_MIX`] percent of
/// [`TINT`] in OKLab into `raised` (the theme's `secondary` surface). The
/// contrast test in this module checks both colours across the supported
/// themes.
#[cfg(test)]
pub fn name_colors(name: &str, dark: bool, raised: Hsla) -> NameColors {
    let hue = name_hue(name);
    let label = if dark { NAME_DARK } else { NAME_LIGHT };
    let name_color = linear_to_hsla(from_oklab(oklch(label, hue)));
    let tint_oklab = oklch(TINT, hue);
    let raised_oklab = to_oklab(hsla_to_linear(raised));
    let share = f64::from(TINT_MIX) / 100.0;
    let mixed = [0, 1, 2].map(|i| share * tint_oklab[i] + (1.0 - share) * raised_oklab[i]);
    let tint_color = linear_to_hsla(from_oklab(mixed));

    NameColors {
        name: name_color,
        tint: tint_color,
    }
}

/// The label of the shortcut `Ctrl+key`, or `⌘key` on macOS.
pub fn chord(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// Coarse charge tier for colouring the sidebar battery indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryLevel {
    /// 25 % or above.
    Normal,
    /// 15 % to 24 %.
    Low,
    /// Below 15 %.
    Critical,
}

/// Battery charge from its voltage: linear from 3300 mV (0 %) to 4200 mV
/// (100 %), clamped.
pub fn battery_percent(mv: u16) -> u8 {
    let span = u32::from(BATTERY_FULL_MV - BATTERY_EMPTY_MV);
    let above = u32::from(mv.clamp(BATTERY_EMPTY_MV, BATTERY_FULL_MV) - BATTERY_EMPTY_MV);

    u8::try_from((above * 100 + span / 2) / span).unwrap_or(100)
}

/// Maps battery voltage `mv` to its [`BatteryLevel`] cue: `< 15` is
/// [`BatteryLevel::Critical`], `< 25` is [`BatteryLevel::Low`], else
/// [`BatteryLevel::Normal`].
pub fn battery_level(mv: u16) -> BatteryLevel {
    let pct = battery_percent(mv);

    if pct < 15 {
        BatteryLevel::Critical
    } else if pct < 25 {
        BatteryLevel::Low
    } else {
        BatteryLevel::Normal
    }
}

/// The time to show for `m`: the sender's clock when it is plausible
/// (within 7 days before to 300 s after `received_at`), else `received_at`.
pub fn display_ts(m: &Message) -> i64 {
    let sent = i64::from(m.sender_ts);
    let earliest = m.received_at - SENDER_TS_PAST_SECS;
    let latest = m.received_at + SENDER_TS_FUTURE_SECS;

    if (earliest..=latest).contains(&sent) {
        sent
    } else {
        m.received_at
    }
}

/// Hover text for a bubble: the sender's timestamp, SNR, and hop count
/// (the last two only when known).
pub fn hover_title(m: &Message) -> String {
    let sent = local(i64::from(m.sender_ts)).format("%Y-%m-%d %H:%M:%S");
    let mut title = format!("Sent {sent}");

    if let Some(snr) = m.snr {
        title.push_str(&format!(" · SNR {snr:.1} dB"));
    }

    if let Some(path) = m.path_len {
        title.push_str(&format!(
            " · {}",
            path_label(i8::try_from(path).unwrap_or(-1))
        ));
    }

    title
}

/// Splits `text` into consecutive pieces, flagging the ones that match
/// `query`. The pieces always add up to `text`.
///
/// The match ignores ASCII case only, like the store's `LIKE`, so every hit
/// the store reports is found here. Pieces are cut on character boundaries,
/// so any UTF-8 text is safe.
pub fn highlight<'a>(text: &'a str, query: &str) -> Vec<(&'a str, bool)> {
    let width = query.len();
    let mut pieces = Vec::new();
    let (mut plain_from, mut at) = (0, 0);

    while width > 0 && at < text.len() {
        if let Some(hit) = text.get(at..at + width)
            && hit.eq_ignore_ascii_case(query)
        {
            if plain_from < at {
                pieces.push((&text[plain_from..at], false));
            }

            pieces.push((hit, true));
            at += width;
            plain_from = at;
        } else {
            at += text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }

    if plain_from < text.len() {
        pieces.push((&text[plain_from..], false));
    }

    pieces
}

#[cfg(test)]
mod tests {
    use hedgerow_core::model::{Direction, ThreadId};

    use super::*;

    /// Unix time of a local wall-clock moment, so tests hold in any zone.
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Local
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .unwrap()
            .timestamp()
    }

    /// An incoming message with the given clocks.
    fn msg(sender_ts: u32, received_at: i64) -> Message {
        Message {
            id: 1,
            thread: ThreadId::Channel(0),
            direction: Direction::In,
            sender: None,
            text: String::new(),
            sender_ts,
            received_at,
            path_len: None,
            snr: None,
            status: DeliveryStatus::Received,
        }
    }

    mod relative_time {
        use super::*;

        const NOW: i64 = 1_760_000_000;

        #[test]
        fn should_say_now_under_a_minute() {
            assert_eq!(relative_time(NOW, NOW - 59), "now");
            assert_eq!(relative_time(NOW, NOW + 30), "now");
        }

        #[test]
        fn should_count_minutes_under_an_hour() {
            assert_eq!(relative_time(NOW, NOW - 60), "1m");
            assert_eq!(relative_time(NOW, NOW - 3599), "59m");
        }

        #[test]
        fn should_count_hours_under_a_day() {
            assert_eq!(relative_time(NOW, NOW - 3600), "1h");
            assert_eq!(relative_time(NOW, NOW - 86_399), "23h");
        }

        #[test]
        fn should_name_the_weekday_within_a_week() {
            let now = at(2026, 10, 14, 12, 0);

            assert_eq!(relative_time(now, at(2026, 10, 12, 12, 0)), "Mon");
            assert_eq!(relative_time(now, at(2026, 10, 8, 12, 0)), "Thu");
        }

        #[test]
        fn should_give_the_date_after_a_week() {
            let now = at(2026, 10, 14, 12, 0);

            assert_eq!(relative_time(now, at(2026, 10, 7, 11, 0)), "7 Oct");
            assert_eq!(relative_time(now, at(2026, 9, 3, 12, 0)), "3 Sep");
        }
    }

    mod day_label {
        use super::*;

        #[test]
        fn should_say_today_for_the_same_local_day() {
            let now = at(2026, 10, 14, 0, 30);

            assert_eq!(day_label(now, at(2026, 10, 14, 0, 5)), "Today");
        }

        #[test]
        fn should_say_yesterday_for_the_previous_local_day() {
            let now = at(2026, 10, 14, 0, 30);

            assert_eq!(day_label(now, at(2026, 10, 13, 23, 59)), "Yesterday");
        }

        #[test]
        fn should_give_weekday_and_date_otherwise() {
            let now = at(2026, 10, 14, 0, 30);

            assert_eq!(day_label(now, at(2026, 10, 12, 12, 0)), "Mon 12 Oct");
        }
    }

    #[test]
    fn clock_should_be_zero_padded_local_time() {
        assert_eq!(clock(at(2026, 10, 14, 9, 5)), "09:05");
        assert_eq!(clock(at(2026, 10, 14, 23, 41)), "23:41");
    }

    #[test]
    fn status_glyph_should_differ_per_status() {
        let glyphs = [
            (DeliveryStatus::Pending, "◷"),
            (DeliveryStatus::Sent, "✓"),
            (DeliveryStatus::Delivered, "✓✓"),
            (DeliveryStatus::Failed, "!"),
            (DeliveryStatus::Received, ""),
        ];

        for (status, glyph) in glyphs {
            assert_eq!(status_glyph(status), glyph, "{status:?}");
        }
    }

    #[test]
    fn path_label_should_name_flood_direct_and_hops() {
        assert_eq!(path_label(-1), "Flood");
        assert_eq!(path_label(0), "Direct");
        assert_eq!(path_label(1), "1 hop");
        assert_eq!(path_label(3), "3 hops");
    }

    mod name_hue {
        use super::*;

        #[test]
        fn should_match_known_fnv1a_values() {
            // FNV-1a/32: "" = 0x811c9dc5, "a" = 0xe40c292c.
            assert_eq!(name_hue(""), 61);
            assert_eq!(name_hue("a"), 340);
        }

        #[test]
        fn should_give_each_demo_name_its_own_hue() {
            // Computed independently of this crate, with FNV-1a/32 modulo 360.
            let expected = [("Alice", 143), ("Bob", 220), ("Carol", 210), ("Dave", 311)];

            for (name, hue) in expected {
                assert_eq!(name_hue(name), hue, "{name}");
            }
        }
    }

    mod name_colors {
        use super::*;

        /// A `#rrggbb` color as gamma-encoded channels in 0..=1.
        fn hex(color: &str) -> Rgb {
            let channel =
                |at: usize| f64::from(u8::from_str_radix(&color[at..at + 2], 16).unwrap()) / 255.0;

            [channel(1), channel(3), channel(5)]
        }

        /// Converts gamma-encoded channels in `0..=1` to an opaque [`Hsla`].
        fn encoded_to_hsla([r, g, b]: Rgb) -> Hsla {
            Rgba {
                r: r as f32,
                g: g as f32,
                b: b as f32,
                a: 1.0,
            }
            .into()
        }

        /// Whether every linear channel is inside sRGB, within rounding.
        fn in_gamut(linear: Rgb) -> bool {
            linear.iter().all(|c| (-1e-6..=1.0 + 1e-6).contains(c))
        }

        /// WCAG relative luminance of linear channels, clamped to sRGB.
        fn luminance(linear: Rgb) -> f64 {
            let [r, g, b] = linear.map(|c| c.clamp(0.0, 1.0));

            0.2126 * r + 0.7152 * g + 0.0722 * b
        }

        /// WCAG contrast ratio of two linear colors.
        fn contrast(a: Rgb, b: Rgb) -> f64 {
            let (a, b) = (luminance(a), luminance(b));

            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }

        /// One sender string for every hue in `0..360`.
        fn senders_for_all_hues() -> Vec<(u16, String)> {
            let mut by_hue: Vec<Option<String>> = vec![None; 360];
            let mut found = 0usize;
            let mut n = 0u32;

            while found < 360 {
                let candidate = format!("sender-{n}");
                let hue = usize::from(name_hue(&candidate));

                if by_hue[hue].is_none() {
                    by_hue[hue] = Some(candidate);
                    found += 1;
                }

                n += 1;
            }

            by_hue
                .into_iter()
                .enumerate()
                .map(|(h, s)| (u16::try_from(h).unwrap(), s.unwrap()))
                .collect()
        }

        /// A fixture theme: name, dark mode, background, foreground and the
        /// raised surface, with `None` meaning the default 5 % mix of foreground
        /// into background.
        type Theme = (
            &'static str,
            bool,
            &'static str,
            &'static str,
            Option<&'static str>,
        );

        const THEMES: [Theme; 6] = [
            ("default-light", false, "#ffffff", "#000000", None),
            ("default-dark", true, "#1a1a1a", "#ffffff", None),
            ("omarchy-dark", true, "#1A1915", "#ECE9E1", Some("#211F1A")),
            ("latte", false, "#EFF1F5", "#4C4F69", Some("#E6E9EF")),
            ("dawn", false, "#FAF4ED", "#575279", Some("#F2E9E1")),
            ("gruvbox", true, "#282828", "#D4BE98", Some("#32302F")),
        ];

        #[test]
        fn should_follow_the_mode_and_the_hue() {
            let raised = encoded_to_hsla(hex("#211F1A"));
            let alice_light = name_colors("Alice", false, raised);
            let alice_dark = name_colors("Alice", true, raised);
            let bob_light = name_colors("Bob", false, raised);
            let bob_dark = name_colors("Bob", true, raised);

            assert_ne!(alice_light.name, alice_dark.name);
            assert_ne!(bob_light.name, bob_dark.name);
            assert_ne!(alice_light.name, bob_light.name);
            assert_ne!(alice_dark.name, bob_dark.name);
            assert_ne!(alice_light.tint, raised);
            assert_ne!(bob_dark.tint, raised);
        }

        #[test]
        fn should_keep_text_readable_on_every_theme() {
            let senders = senders_for_all_hues();

            for (theme_name, dark, bg, fg, raised) in THEMES {
                let (bg, fg) = (hex(bg), hex(fg));
                let raised_encoded =
                    raised.map_or_else(|| [0, 1, 2].map(|i| 0.05 * fg[i] + 0.95 * bg[i]), hex);
                let raised_hsla = encoded_to_hsla(raised_encoded);
                let label = if dark { NAME_DARK } else { NAME_LIGHT };

                for (hue, sender) in &senders {
                    let raw_name = from_oklab(oklch(label, *hue));
                    let raw_tint = from_oklab(oklch(TINT, *hue));

                    assert!(
                        in_gamut(raw_name) && in_gamut(raw_tint),
                        "{theme_name} hue {hue}: name {raw_name:?} or tint {raw_tint:?} outside sRGB"
                    );

                    let colors = name_colors(sender, dark, raised_hsla);
                    let name_ratio = contrast(hsla_to_linear(colors.name), linear(bg));

                    assert!(
                        name_ratio >= 4.5,
                        "{theme_name} hue {hue}: name on background is {name_ratio:.2}"
                    );

                    let bubble_ratio = contrast(linear(fg), hsla_to_linear(colors.tint));

                    assert!(
                        bubble_ratio >= 4.5,
                        "{theme_name} hue {hue}: text on bubble is {bubble_ratio:.2}"
                    );
                }
            }
        }
    }

    #[test]
    fn chord_should_name_the_platform_modifier() {
        if cfg!(target_os = "macos") {
            assert_eq!(chord("B"), "⌘B");
        } else {
            assert_eq!(chord("B"), "Ctrl+B");
            assert_eq!(chord(","), "Ctrl+,");
        }
    }

    mod battery_percent {
        use super::*;

        #[test]
        fn should_be_linear_between_empty_and_full() {
            assert_eq!(battery_percent(3300), 0);
            assert_eq!(battery_percent(3750), 50);
            assert_eq!(battery_percent(4200), 100);
        }

        #[test]
        fn should_clamp_outside_the_range() {
            assert_eq!(battery_percent(0), 0);
            assert_eq!(battery_percent(3000), 0);
            assert_eq!(battery_percent(4500), 100);
        }
    }

    mod battery_level {
        use super::*;

        #[test]
        fn should_classify_critical_low_and_normal_at_thresholds() {
            let cases = [
                (3300, 0, BatteryLevel::Critical),
                (3426, 14, BatteryLevel::Critical),
                (3435, 15, BatteryLevel::Low),
                (3516, 24, BatteryLevel::Low),
                (3525, 25, BatteryLevel::Normal),
                (4200, 100, BatteryLevel::Normal),
            ];

            for (mv, expected_pct, expected_level) in cases {
                assert_eq!(battery_percent(mv), expected_pct, "{mv} mV");
                assert_eq!(
                    battery_level(mv),
                    expected_level,
                    "{mv} mV ({expected_pct}%)"
                );
            }
        }
    }

    mod display_ts {
        use super::*;

        const RECEIVED: i64 = 1_760_000_000;

        #[test]
        fn should_use_sender_ts_at_the_lower_bound() {
            let sent = u32::try_from(RECEIVED - 7 * 86_400).unwrap();

            assert_eq!(display_ts(&msg(sent, RECEIVED)), i64::from(sent));
        }

        #[test]
        fn should_use_received_at_below_the_lower_bound() {
            let sent = u32::try_from(RECEIVED - 7 * 86_400 - 1).unwrap();

            assert_eq!(display_ts(&msg(sent, RECEIVED)), RECEIVED);
        }

        #[test]
        fn should_use_sender_ts_at_the_upper_bound() {
            let sent = u32::try_from(RECEIVED + 300).unwrap();

            assert_eq!(display_ts(&msg(sent, RECEIVED)), i64::from(sent));
        }

        #[test]
        fn should_use_received_at_above_the_upper_bound() {
            let sent = u32::try_from(RECEIVED + 301).unwrap();

            assert_eq!(display_ts(&msg(sent, RECEIVED)), RECEIVED);
        }
    }

    mod hover_title {
        use super::*;

        #[test]
        fn should_show_sender_time_snr_and_hops_when_known() {
            let sent = u32::try_from(at(2026, 10, 14, 9, 5)).unwrap();
            let mut m = msg(sent, i64::from(sent));

            m.snr = Some(6.5);
            m.path_len = Some(2);

            assert_eq!(
                hover_title(&m),
                "Sent 2026-10-14 09:05:00 · SNR 6.5 dB · 2 hops"
            );
        }

        #[test]
        fn should_omit_snr_and_hops_when_unknown() {
            let sent = u32::try_from(at(2026, 10, 14, 9, 5)).unwrap();

            assert_eq!(
                hover_title(&msg(sent, i64::from(sent))),
                "Sent 2026-10-14 09:05:00"
            );
        }
    }

    mod highlight {
        use super::*;

        #[test]
        fn should_flag_every_match_ignoring_ascii_case() {
            assert_eq!(
                highlight("Net NET net", "net"),
                [
                    ("Net", true),
                    (" ", false),
                    ("NET", true),
                    (" ", false),
                    ("net", true)
                ]
            );
        }

        #[test]
        fn should_keep_the_texts_own_case_in_the_hit() {
            assert_eq!(
                highlight("Loud and clear", "AND"),
                [("Loud ", false), ("and", true), (" clear", false)]
            );
        }

        #[test]
        fn should_cut_on_character_boundaries_in_utf8_text() {
            assert_eq!(
                highlight("café ☕ café", "é"),
                [("caf", false), ("é", true), (" ☕ caf", false), ("é", true)]
            );
            assert_eq!(
                highlight("日本語のテスト", "のテ"),
                [("日本語", false), ("のテ", true), ("スト", false)]
            );
        }

        #[test]
        fn should_not_match_inside_a_multibyte_character() {
            // 'é' is 0xC3 0xA9; a query of the single byte-width ASCII "ab" must
            // never be compared against a slice that splits it.
            assert_eq!(highlight("éé", "ab"), [("éé", false)]);
        }

        #[test]
        fn should_return_the_text_whole_when_nothing_matches() {
            assert_eq!(highlight("hello", "xyz"), [("hello", false)]);
            assert_eq!(highlight("hi", "longer than the text"), [("hi", false)]);
        }

        #[test]
        fn should_return_the_text_whole_for_an_empty_query() {
            assert_eq!(highlight("hello", ""), [("hello", false)]);
        }

        #[test]
        fn should_return_nothing_for_empty_text() {
            assert!(highlight("", "a").is_empty());
        }

        #[test]
        fn should_add_up_to_the_original_text() {
            let text = "aXbxXc";
            let joined: String = highlight(text, "x")
                .iter()
                .map(|(piece, _)| *piece)
                .collect();

            assert_eq!(joined, text);
        }
    }

    mod theme_and_chromaticity_primitives {
        use gpui_kit::component::try_parse_color;

        use super::*;

        fn parse(hex: &str) -> Hsla {
            try_parse_color(hex).unwrap()
        }

        #[test]
        fn initials_handles_empty_hashtags_and_multiword() {
            assert_eq!(initials(""), "?");
            assert_eq!(initials("   \t\n  "), "?");
            assert_eq!(initials("Alice"), "AL");
            assert_eq!(initials("a"), "A");
            assert_eq!(initials("#test"), "TE");
            assert_eq!(initials("##mesh"), "ME");
            assert_eq!(initials("#"), "#");
            assert_eq!(initials("###"), "#");
            assert_eq!(initials("Alice Bob"), "AB");
            assert_eq!(initials("  alice   smith "), "AS");
            assert_eq!(initials("Alice Bob Carol"), "AB");
        }

        #[test]
        fn palette_index_is_deterministic_and_guards_empty_len() {
            assert_eq!(palette_index("Alice", 0), 0);
            assert_eq!(palette_index("", 0), 0);

            for name in ["", "a", "Alice", "Bob", "Carol", "#public"] {
                let first = palette_index(name, 6);
                let second = palette_index(name, 6);

                assert_eq!(first, second, "{name}: index must be deterministic");
                assert!(first < 6, "{name}: index out of range");
            }

            // Known 32-bit FNV-1a values modulo 6.
            assert_eq!(palette_index("", 6), (0x811c_9dc5_usize) % 6);
            assert_eq!(palette_index("a", 6), (0xe40c_292c_usize) % 6);
        }

        #[test]
        fn pill_and_sender_bubble_colors_meet_wcag_across_feasible_themes() {
            struct ThemeFixture {
                name: &'static str,
                bg: &'static str,
                raised: &'static str,
                fg: &'static str,
                palette: [&'static str; 6],
            }

            let fixtures = [
                ThemeFixture {
                    name: "omarchy-dark",
                    bg: "#1A1915",
                    raised: "#211F1A",
                    fg: "#ECE9E1",
                    palette: [
                        "#2B50A8", "#689D6A", "#98971A", "#D79921", "#B16286", "#CC241D",
                    ],
                },
                ThemeFixture {
                    name: "latte",
                    bg: "#EFF1F5",
                    raised: "#E6E9EF",
                    fg: "#4C4F69",
                    palette: [
                        "#1E66F5", "#179299", "#40A02B", "#DF8E1D", "#8839EF", "#D20F39",
                    ],
                },
                ThemeFixture {
                    name: "dawn",
                    bg: "#FAF4ED",
                    raised: "#F2E9E1",
                    fg: "#575279",
                    palette: [
                        "#286983", "#56949F", "#56949F", "#EA9D34", "#907AA9", "#B4637A",
                    ],
                },
                ThemeFixture {
                    name: "gruvbox",
                    bg: "#282828",
                    raised: "#32302F",
                    fg: "#D4BE98",
                    palette: [
                        "#458588", "#689D6A", "#98971A", "#D79921", "#B16286", "#CC241D",
                    ],
                },
                ThemeFixture {
                    name: "default-light",
                    bg: "#FFFFFF",
                    raised: "#F2F2F2",
                    fg: "#000000",
                    palette: [
                        "#2563EB", "#06B6D4", "#16A34A", "#EAB308", "#A855F7", "#DC2626",
                    ],
                },
                ThemeFixture {
                    name: "default-dark",
                    bg: "#1A1A1A",
                    raised: "#262626",
                    fg: "#FFFFFF",
                    palette: [
                        "#3B82F6", "#22D3EE", "#22C55E", "#FACC15", "#C084FC", "#EF4444",
                    ],
                },
            ];

            // Find one sender name for every slot 0..6.
            let mut senders: [Option<String>; 6] = Default::default();
            let mut n = 0u32;

            while senders.iter().any(Option::is_none) {
                let candidate = format!("sender-{n}");
                let idx = palette_index(&candidate, 6);

                if senders[idx].is_none() {
                    senders[idx] = Some(candidate);
                }

                n += 1;
            }

            let senders: Vec<String> = senders.into_iter().map(Option::unwrap).collect();

            for fixture in &fixtures {
                let bg = parse(fixture.bg);
                let raised = parse(fixture.raised);
                let fg = parse(fixture.fg);
                let palette = fixture.palette.map(parse);

                for (slot, (accent, sender)) in palette.iter().zip(&senders).enumerate() {
                    let pill_bg = pill_colors(*accent, bg);
                    let pill_bg_ratio = theme::contrast_ratio(pill_bg.fg, pill_bg.bg);

                    assert!(
                        pill_bg_ratio >= 4.5,
                        "{} slot {slot}: pill_colors on bg contrast {pill_bg_ratio:.2} (< 4.5)",
                        fixture.name
                    );

                    let pill_raised = pill_colors(*accent, raised);
                    let pill_raised_ratio = theme::contrast_ratio(pill_raised.fg, pill_raised.bg);

                    assert!(
                        pill_raised_ratio >= 4.5,
                        "{} slot {slot}: pill_colors on raised contrast {pill_raised_ratio:.2} (< 4.5)",
                        fixture.name
                    );

                    let bubble = sender_bubble_colors(sender, &palette, bg, raised, fg);
                    let name_ratio = theme::contrast_ratio(bubble.name, bg);
                    let body_ratio = theme::contrast_ratio(fg, bubble.tint);

                    assert!(
                        name_ratio >= 4.5,
                        "{} slot {slot}: sender name contrast {name_ratio:.2} (< 4.5)",
                        fixture.name
                    );
                    assert!(
                        body_ratio >= 4.5,
                        "{} slot {slot}: bubble body text contrast {body_ratio:.2} (< 4.5)",
                        fixture.name
                    );
                }
            }
        }

        #[test]
        fn infeasible_contrast_inputs_terminate_with_safe_fallbacks() {
            let black = parse("#000000");
            let white = parse("#ffffff");
            let mid_gray = parse("#777777");

            let resolved = theme::ensure_contrast_on(mid_gray, &[black, white], 4.5);

            assert!(
                resolved == black || resolved == white,
                "infeasible mutually incompatible surfaces must return black or white fallback"
            );

            let bubble = sender_bubble_colors("Alice", &[black; 6], white, white, white);

            assert_eq!(
                bubble.tint, white,
                "infeasible raised surface must terminate cleanly returning unmodified raised"
            );
        }
    }
}
