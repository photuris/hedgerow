//! Views, bundled icon helpers, and the desktop scale constants shared across
//! panes.

pub mod chat;
pub mod composer;
pub mod confirm;
pub mod contacts;
pub mod input;
pub mod layers;
pub mod search;
pub mod settings;
pub mod sidebar;
pub mod text;
pub mod toast;

use gpui_kit::{
    App, AssetSource as _, ElementId, FontWeight, Hsla, IntoElement, ParentElement as _, Pixels,
    SharedString, Styled as _,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, Theme as KitTheme,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

pub use self::text::{labelled, text};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Archive,
        ArchiveRestore,
        AtSign,
        BatteryFull,
        BatteryLow,
        BatteryMedium,
        BatteryWarning,
        Bell,
        BellOff,
        Bluetooth,
        Check,
        CheckCheck,
        CircleAlert,
        CircleCheck,
        Clock,
        Command,
        Copy,
        Cpu,
        Hash,
        Info,
        Lock,
        MessageSquare,
        Plug,
        Plus,
        Radio,
        RadioTower,
        RefreshCw,
        RotateCcw,
        Send,
        Share2,
        SlidersHorizontal,
        Thermometer,
        TriangleAlert,
        Usb,
        Users,
        Waypoints,
        Wifi
    ]
);

/// Eyebrow and table header font size.
pub const TEXT_EYEBROW: Pixels = px(11.);

/// Caption and metadata font size.
pub const TEXT_CAPTION: Pixels = px(12.);

/// Body font size.
pub const TEXT_BODY: Pixels = px(14.);

/// Pane title and settings section heading font size.
pub const TEXT_TITLE: Pixels = px(16.);

/// Minimum height of buttons, inputs, and selects.
pub const CONTROL_H: Pixels = px(28.);

/// Minimum height of table rows.
pub const ROW_H: Pixels = px(32.);

/// Height of aligned pane header bars.
pub const BAR_H: Pixels = px(44.);

/// Standard page gutter and padding.
pub const GUTTER: Pixels = px(16.);

/// Corner radius for buttons, inputs, rows, and menus.
pub const RADIUS_CONTROL: Pixels = px(8.);

/// Corner radius for navigation items.
pub const RADIUS_NAV: Pixels = px(10.);

/// Corner radius for bubbles, floating cards, and dialogs.
pub const RADIUS_CARD: Pixels = px(12.);

/// Loads a Lucide icon embedded in [`ExtraIcons`] that is outside the default
/// component icon bundle.
pub fn extra_icon(name: AssetIconName) -> Icon {
    let path = name.path();

    match ExtraIcons.load(path.as_ref()).ok().flatten() {
        Some(bytes) => Icon::default().data(&bytes),
        None => Icon::new(name),
    }
}

/// Six-hue semantic palette derived from the active theme's base ANSI colours.
#[allow(dead_code, reason = "shared palette helper for pane views")]
pub fn semantic_palette(theme: &KitTheme) -> [Hsla; 6] {
    [
        theme.blue,
        theme.cyan,
        theme.green,
        theme.yellow,
        theme.magenta,
        theme.red,
    ]
}

/// Deterministic categorical hue from [`semantic_palette`] for `name`.
#[allow(dead_code, reason = "shared categorical colour helper for pane views")]
pub fn categorical_color(name: &str, theme: &KitTheme) -> Hsla {
    let palette = semantic_palette(theme);

    palette[crate::format::palette_index(name, palette.len())]
}

/// Unhighlighted uppercase section eyebrow rendered in muted ink with no
/// background fill, border, pill chrome, or accent tint.
#[allow(dead_code, reason = "shared section heading primitive for pane views")]
pub fn eyebrow(label: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let label: SharedString = label.into();
    let upper = label.to_uppercase();

    div()
        .text_size(TEXT_EYEBROW)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text(upper))
}

/// Decorative circular monogram badge tinted from [`categorical_color`] and
/// rendered as plain text (excluded from `test_support::texts()`).
#[allow(dead_code, reason = "shared avatar primitive for pane views")]
pub fn monogram_avatar(name: &str, size_px: f32, surface: Hsla, cx: &App) -> impl IntoElement {
    let accent = categorical_color(name, cx.theme());
    let colors = crate::format::pill_colors(accent, surface);
    let glyph: SharedString = crate::format::initials(name).into();
    let font_px = (size_px * 0.42).clamp(9.0, 14.0);

    div()
        .flex_none()
        .w(px(size_px))
        .h(px(size_px))
        .rounded_full()
        .bg(colors.bg)
        .border_1()
        .border_color(colors.border)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(font_px))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.fg)
        .child(glyph)
}

/// Compact raised monospace keycap chip for shortcut hints.
#[allow(dead_code, reason = "shared keycap primitive for shortcut hints")]
pub fn kbd_badge(chord: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();

    div()
        .flex_none()
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .rounded(px(4.))
        .px(px(5.))
        .py(px(1.))
        .text_size(TEXT_EYEBROW)
        .font_family(theme.mono_font_family.clone())
        .text_color(theme.muted_foreground)
        .child(text(chord))
}

/// Builds a scoped [`ElementId`] pairing a static `prefix` with `key`.
pub fn keyed_id(prefix: &'static str, key: impl Into<SharedString>) -> ElementId {
    ElementId::from((ElementId::from(prefix), key.into()))
}

/// A left-aligned sidebar or settings navigation button whose active state is
/// exposed through accessibility `selected`, marked by a 3 px inset left accent
/// rail, and whose label is drawn through [`text`].
pub fn nav_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    let label: SharedString = label.into();
    let theme = cx.theme();

    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .relative()
        .rounded(RADIUS_NAV)
        .selected(active)
        .when(active, |b| {
            b.bg(theme.list_active)
                .text_color(theme.primary)
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .child(div().w(px(3.)).h(px(16.)).rounded_full().bg(theme.primary)),
                )
        })
        .accessibility_label(label.clone())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .child(text(label)),
        )
}

#[cfg(test)]
mod tests {
    mod theme_and_chromaticity_primitives {
        use gpui_kit::{
            AppContext as _, AssetSource as _, Bounds, Context, IntoElement, ParentElement as _,
            Point, Render, Styled as _, TestAppContext, Window, WindowBounds, WindowOptions,
            assets::IconName as AssetIconName, base::test_support, component::ActiveTheme as _,
            div, px, size, test::TestWindowExt as _,
        };

        use crate::views::{self, ExtraIcons, toast::StatusTone};

        #[test]
        fn extra_icons_all_load_non_empty_svg_bytes() {
            let icons = [
                AssetIconName::Archive,
                AssetIconName::ArchiveRestore,
                AssetIconName::AtSign,
                AssetIconName::BatteryFull,
                AssetIconName::BatteryLow,
                AssetIconName::BatteryMedium,
                AssetIconName::BatteryWarning,
                AssetIconName::Bell,
                AssetIconName::BellOff,
                AssetIconName::Bluetooth,
                AssetIconName::Check,
                AssetIconName::CheckCheck,
                AssetIconName::CircleAlert,
                AssetIconName::CircleCheck,
                AssetIconName::Clock,
                AssetIconName::Command,
                AssetIconName::Copy,
                AssetIconName::Cpu,
                AssetIconName::Hash,
                AssetIconName::Info,
                AssetIconName::Lock,
                AssetIconName::MessageSquare,
                AssetIconName::Plug,
                AssetIconName::Plus,
                AssetIconName::Radio,
                AssetIconName::RadioTower,
                AssetIconName::RefreshCw,
                AssetIconName::RotateCcw,
                AssetIconName::Send,
                AssetIconName::Share2,
                AssetIconName::SlidersHorizontal,
                AssetIconName::Thermometer,
                AssetIconName::TriangleAlert,
                AssetIconName::Usb,
                AssetIconName::Users,
                AssetIconName::Waypoints,
                AssetIconName::Wifi,
            ];

            for icon in icons {
                let path = icon.path();
                let bytes = ExtraIcons
                    .load(path.as_ref())
                    .unwrap_or_else(|e| panic!("failed to load {icon:?} ({path}): {e}"))
                    .unwrap_or_else(|| panic!("missing embedded icon {icon:?} ({path})"));

                assert!(
                    !bytes.is_empty(),
                    "embedded icon {icon:?} ({path}) returned empty bytes"
                );
                assert!(
                    bytes.windows(4).any(|w| w == b"<svg"),
                    "embedded icon {icon:?} ({path}) is not SVG markup"
                );
            }
        }

        struct PrimitivesProbe {
            tone: StatusTone,
        }

        impl Render for PrimitivesProbe {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let surface = cx.theme().background;

                div()
                    .size_full()
                    .child(views::eyebrow("Channels", cx))
                    .child(views::monogram_avatar("Alice Bob", 28.0, surface, cx))
                    .child(views::kbd_badge("Ctrl+K", cx))
                    .child(views::toast::render_toned(
                        "Saved".to_string(),
                        self.tone,
                        cx,
                    ))
            }
        }

        #[gpui_kit::test]
        fn shared_primitives_and_toast_tone_markers_render_cleanly(cx: &mut TestAppContext) {
            const {
                assert!(views::layers::PRIORITY_PALETTE == 4);
                assert!(views::layers::PRIORITY_PALETTE < views::layers::PRIORITY_TOAST);
            }

            cx.update(|cx| {
                gpui_kit::init(cx);
                let theme = cx.theme();
                let palette = views::semantic_palette(theme);

                assert_eq!(
                    palette,
                    [
                        theme.blue,
                        theme.cyan,
                        theme.green,
                        theme.yellow,
                        theme.magenta,
                        theme.red,
                    ]
                );
                assert_eq!(
                    views::categorical_color("Alice", theme),
                    palette[crate::format::palette_index("Alice", 6)]
                );
            });

            for (tone, marker) in [
                (StatusTone::Info, "toast-info"),
                (StatusTone::Success, "toast-success"),
                (StatusTone::Warning, "toast-warning"),
                (StatusTone::Error, "toast-error"),
            ] {
                let (window, _view) = cx.update(|cx| {
                    let bounds = Bounds {
                        origin: Point::default(),
                        size: size(px(400.), px(300.)),
                    };

                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            ..WindowOptions::default()
                        },
                        cx,
                        |_window, cx| cx.new(|_| PrimitivesProbe { tone }),
                    )
                    .expect("open probe window")
                });

                cx.run_until_parked();
                let (found, texts) = cx
                    .update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        let found = window.try_find(marker).is_some();
                        let texts: Vec<String> = test_support::texts(window)
                            .into_iter()
                            .map(|t| t.text().to_string())
                            .collect();

                        (found, texts)
                    })
                    .expect("inspect probe window");

                assert!(found, "expected toast marker `{marker}` for {tone:?}");
                assert!(
                    texts.iter().any(|t| t == "CHANNELS"),
                    "eyebrow must record uppercase label: {texts:?}"
                );
                assert!(
                    texts.iter().any(|t| t == "Ctrl+K"),
                    "kbd_badge must record chord: {texts:?}"
                );
                assert!(
                    !texts.iter().any(|t| t == "AB"),
                    "monogram_avatar must not pollute test_support::texts(): {texts:?}"
                );
            }
        }
    }
}
