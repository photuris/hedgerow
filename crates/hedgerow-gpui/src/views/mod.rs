//! Views, bundled icon helpers, and the desktop scale constants shared across
//! panes.

pub mod confirm;
pub mod input;
pub mod layers;
pub mod search;
pub mod sidebar;
pub mod text;
pub mod toast;

use gpui_kit::{
    App, AssetSource as _, ElementId, FontWeight, ParentElement as _, Pixels, SharedString,
    Styled as _,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

pub use self::text::{labelled, text};

gpui_kit::assets::icon_assets!(ExtraIcons, [BellOff, Users]);

/// Eyebrow and table header font size.
pub const TEXT_EYEBROW: Pixels = px(11.);

/// Caption and metadata font size.
pub const TEXT_CAPTION: Pixels = px(12.);

/// Secondary text font size.
#[allow(dead_code, reason = "used by chat and settings views")]
pub const TEXT_SMALL: Pixels = px(13.);

/// Body font size.
pub const TEXT_BODY: Pixels = px(14.);

/// Pane title and settings section heading font size.
pub const TEXT_TITLE: Pixels = px(16.);

/// Level-two heading font size.
#[allow(dead_code, reason = "used by settings views")]
pub const TEXT_H2: Pixels = px(20.);

/// Level-one heading font size.
#[allow(dead_code, reason = "used by pane headers")]
pub const TEXT_H1: Pixels = px(24.);

/// Hero display font size.
#[allow(dead_code, reason = "used by hero display headings")]
pub const TEXT_HERO: Pixels = px(32.);

/// Minimum height of buttons, inputs, and selects.
#[allow(dead_code, reason = "used by form controls")]
pub const CONTROL_H: Pixels = px(28.);

/// Minimum height of table rows.
#[allow(dead_code, reason = "used by contacts and channels tables")]
pub const ROW_H: Pixels = px(32.);

/// Height of aligned pane header bars.
pub const BAR_H: Pixels = px(44.);

/// Standard page gutter and padding.
pub const GUTTER: Pixels = px(16.);

/// Corner radius for chips and tags.
#[allow(dead_code, reason = "used by filter chips and tags")]
pub const RADIUS_CHIP: Pixels = px(4.);

/// Corner radius for buttons, inputs, rows, and menus.
pub const RADIUS_CONTROL: Pixels = px(8.);

/// Corner radius for navigation items.
pub const RADIUS_NAV: Pixels = px(10.);

/// Corner radius for bubbles, floating cards, and dialogs.
pub const RADIUS_CARD: Pixels = px(12.);

/// Loads a Lucide icon embedded in [`ExtraIcons`] (`BellOff`, `Users`) that is
/// outside the default component icon bundle.
pub fn extra_icon(name: AssetIconName) -> Icon {
    let path = name.path();

    match ExtraIcons.load(path.as_ref()).ok().flatten() {
        Some(bytes) => Icon::default().data(&bytes),
        None => Icon::new(name),
    }
}

/// Builds a scoped [`ElementId`] pairing a static `prefix` with `key`.
pub fn keyed_id(prefix: &'static str, key: impl Into<SharedString>) -> ElementId {
    ElementId::from((ElementId::from(prefix), key.into()))
}

/// A left-aligned sidebar or settings navigation button whose active state is
/// exposed through accessibility `selected` and whose label is drawn through
/// [`text`].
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
        )
}
