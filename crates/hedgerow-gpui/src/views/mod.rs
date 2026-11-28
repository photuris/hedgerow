//! Views and the desktop scale constants shared across panes.

#![allow(dead_code, reason = "shared layout scale constants for views")]

pub mod text;

use gpui_kit::{Pixels, px};

#[allow(unused_imports, reason = "text helper re-exported for views")]
pub use self::text::labelled;
pub use self::text::text;

/// Eyebrow and table header font size.
pub const TEXT_EYEBROW: Pixels = px(11.);

/// Caption and metadata font size.
pub const TEXT_CAPTION: Pixels = px(12.);

/// Secondary text font size.
pub const TEXT_SMALL: Pixels = px(13.);

/// Body font size.
pub const TEXT_BODY: Pixels = px(14.);

/// Pane title and settings section heading font size.
pub const TEXT_TITLE: Pixels = px(16.);

/// Level-two heading font size.
pub const TEXT_H2: Pixels = px(20.);

/// Level-one heading font size.
pub const TEXT_H1: Pixels = px(24.);

/// Hero display font size.
pub const TEXT_HERO: Pixels = px(32.);

/// Minimum height of buttons, inputs, and selects.
pub const CONTROL_H: Pixels = px(28.);

/// Minimum height of table rows.
pub const ROW_H: Pixels = px(32.);

/// Height of aligned pane header bars.
pub const BAR_H: Pixels = px(44.);

/// Standard page gutter and padding.
pub const GUTTER: Pixels = px(16.);

/// Corner radius for chips and tags.
pub const RADIUS_CHIP: Pixels = px(4.);

/// Corner radius for buttons, inputs, rows, and menus.
pub const RADIUS_CONTROL: Pixels = px(8.);

/// Corner radius for navigation items.
pub const RADIUS_NAV: Pixels = px(10.);

/// Corner radius for bubbles, floating cards, and dialogs.
pub const RADIUS_CARD: Pixels = px(12.);
