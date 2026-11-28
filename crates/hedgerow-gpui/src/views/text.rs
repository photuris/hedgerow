//! Text helpers that paint strings and record them for headless UI tests.

#![allow(dead_code, reason = "text helpers used by views")]

use gpui_kit::{IntoElement, ParentElement as _, SharedString, base::TestTextExt as _, div};

/// Draws `s` and records the exact string for UI test queries.
pub fn text(s: impl Into<SharedString>) -> impl IntoElement {
    let s: SharedString = s.into();

    div().child(s.clone()).test_text(s)
}

/// Wraps a kit control that draws `s` as its own label (such as a `Button` or
/// `Tag`) so headless UI tests observe `s` without altering the control.
pub fn labelled<E: IntoElement>(control: E, s: impl Into<SharedString>) -> impl IntoElement {
    control.test_text(s)
}
