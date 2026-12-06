//! Views, bundled icon helpers, and the desktop scale constants shared across
//! panes.

pub mod chat;
pub mod composer;
pub mod confirm;
pub mod contacts;
pub mod input;
pub mod layers;
pub mod palette;
pub mod search;
pub mod settings;
pub mod sidebar;
pub mod text;
pub mod toast;

use gpui_kit::{
    App, AssetSource as _, ClickEvent, Div, ElementId, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, SharedString, StyleRefinement, Styled,
    TestSupportExt as _, Window,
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
/// rail positioned against the outer button bounds, and whose label is drawn
/// through [`text`].
pub struct NavButton {
    id: ElementId,
    button: Button,
    active: bool,
    rail_color: Hsla,
}

impl NavButton {
    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.button = self.button.icon(icon.into());
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.button = self.button.tooltip(tooltip);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }
}

impl Styled for NavButton {
    fn style(&mut self) -> &mut StyleRefinement {
        self.button.style()
    }
}

impl IntoElement for NavButton {
    type Element = Div;

    fn into_element(self) -> Self::Element {
        let rail_id = ElementId::from((self.id, SharedString::from("rail")));

        div()
            .relative()
            .w_full()
            .child(self.button)
            .when(self.active, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id(rail_id)
                                .test_support()
                                .w(px(3.))
                                .h(px(16.))
                                .rounded_full()
                                .bg(self.rail_color),
                        ),
                )
            })
    }
}

/// Builds a left-aligned sidebar or settings navigation button with reserved
/// leading padding so the active 3 px inset left accent rail never overlaps
/// icons or label text.
pub fn nav_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> NavButton {
    let id: ElementId = id.into();
    let label: SharedString = label.into();
    let theme = cx.theme();

    let button = Button::new(id.clone())
        .ghost()
        .small()
        .w_full()
        .pl(px(10.))
        .pr_2()
        .rounded(RADIUS_NAV)
        .selected(active)
        .when(active, |b| {
            b.bg(theme.list_active)
                .text_color(theme.primary)
                .font_weight(FontWeight::SEMIBOLD)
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
        );

    NavButton {
        id,
        button,
        active,
        rail_color: theme.primary,
    }
}

#[cfg(test)]
mod tests {
    mod theme_and_chromaticity_primitives {
        use gpui_kit::{
            AppContext as _, AssetSource as _, Bounds, Context, IntoElement, ParentElement as _,
            Point, Render, Styled as _, TestAppContext, Window, WindowBounds, WindowOptions,
            assets::IconName as AssetIconName,
            base::test_support,
            component::{ActiveTheme as _, Selectable as _},
            div, px, size,
            test::TestWindowExt as _,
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

        struct NavButtonProbe;

        impl Render for NavButtonProbe {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(200.))
                    .flex()
                    .flex_col()
                    .child(views::nav_button(
                        "nav-active-plain",
                        "Connection",
                        true,
                        cx,
                    ))
                    .child(views::nav_button("nav-inactive-plain", "Device", false, cx))
                    .child(
                        views::nav_button("nav-active-icon", "Contacts", true, cx)
                            .icon(views::extra_icon(AssetIconName::Users)),
                    )
            }
        }

        #[gpui_kit::test]
        fn nav_button_active_rail_clears_label_and_icon_bounds(cx: &mut TestAppContext) {
            let (window, _view) = cx.update(|cx| {
                gpui_kit::init(cx);
                let bounds = Bounds {
                    origin: Point::default(),
                    size: size(px(200.), px(200.)),
                };

                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..WindowOptions::default()
                    },
                    cx,
                    |_window, cx| cx.new(|_| NavButtonProbe),
                )
                .expect("open nav button probe window")
            });

            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);

                let plain_btn = window.find("nav-active-plain");
                let plain_rail = window
                    .try_find(gpui_kit::ElementId::from((
                        gpui_kit::ElementId::from("nav-active-plain"),
                        gpui_kit::SharedString::from("rail"),
                    )))
                    .expect("active plain nav button must render rail");
                let inactive_btn = window.find("nav-inactive-plain");
                let inactive_rail = window.try_find(gpui_kit::ElementId::from((
                    gpui_kit::ElementId::from("nav-inactive-plain"),
                    gpui_kit::SharedString::from("rail"),
                )));
                let icon_btn = window.find("nav-active-icon");
                let icon_rail = window
                    .try_find(gpui_kit::ElementId::from((
                        gpui_kit::ElementId::from("nav-active-icon"),
                        gpui_kit::SharedString::from("rail"),
                    )))
                    .expect("active icon nav button must render rail");

                assert_eq!(plain_btn.label(), Some("Connection"));
                assert_eq!(inactive_btn.label(), Some("Device"));
                assert_eq!(icon_btn.label(), Some("Contacts"));
                assert!(views::nav_button("check-active", "Active", true, cx).button.is_selected());
                assert!(
                    !views::nav_button("check-inactive", "Inactive", false, cx)
                        .button
                        .is_selected()
                );
                assert!(inactive_rail.is_none(), "inactive nav button must omit rail");

                for (name, btn, rail) in [
                    ("plain", &plain_btn, &plain_rail),
                    ("icon", &icon_btn, &icon_rail),
                ] {
                    let b = btn.bounds();
                    let r = rail.bounds();
                    assert_eq!(
                        r.origin.x - b.origin.x,
                        px(2.),
                        "{name} rail must sit 2px inside outer button (btn={b:?}, rail={r:?})"
                    );
                    assert_eq!(r.size.width, px(3.), "{name} rail width must be 3px");
                    assert_eq!(r.size.height, px(16.), "{name} rail height must be 16px");
                }

                let texts = test_support::texts(window);
                let plain_labels: Vec<_> = texts
                    .iter()
                    .filter(|t| t.text() == "Connection")
                    .collect();
                let inactive_labels: Vec<_> =
                    texts.iter().filter(|t| t.text() == "Device").collect();
                let icon_labels: Vec<_> =
                    texts.iter().filter(|t| t.text() == "Contacts").collect();

                assert_eq!(plain_labels.len(), 1, "active plain label recorded once");
                assert_eq!(inactive_labels.len(), 1, "inactive plain label recorded once");
                assert_eq!(icon_labels.len(), 1, "active icon label recorded once");

                let plain_rail_right = plain_rail.bounds().right();
                let plain_label_left = plain_labels[0].bounds().left();
                assert!(
                    plain_label_left >= plain_rail_right + px(4.),
                    "plain label ({plain_label_left:?}) must clear active rail ({plain_rail_right:?})"
                );
                assert_eq!(
                    plain_label_left,
                    inactive_labels[0].bounds().left(),
                    "active and inactive plain nav labels must align horizontally"
                );

                let icon_rail_right = icon_rail.bounds().right();
                let icon_label_left = icon_labels[0].bounds().left();
                assert!(
                    icon_label_left > plain_label_left,
                    "icon nav label ({icon_label_left:?}) must sit right of plain label ({plain_label_left:?}) leaving room for leading icon"
                );
                assert!(
                    icon_label_left >= icon_rail_right + px(16.),
                    "icon nav label ({icon_label_left:?}) must clear both rail ({icon_rail_right:?}) and icon"
                );
            })
            .expect("inspect nav button probe window");
        }
    }
}
