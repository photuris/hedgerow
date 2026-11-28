//! The transient notice shown for session `Notice` updates and user feedback.

use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _, component::ActiveTheme as _, deferred, div, px, relative,
};

use crate::app::Ui;
use crate::views;

/// Passive bottom-right toast drawn at priority 5; `None` while there is no
/// notice. Takes no focus and no input.
pub fn render(ui: &Entity<Ui>, cx: &App) -> Option<AnyElement> {
    let text = ui.read(cx).toast.clone()?;
    let theme = cx.theme();

    Some(
        deferred(
            div()
                .id("toast")
                .test_support()
                .absolute()
                .right(views::GUTTER)
                .bottom(views::GUTTER)
                .max_w(relative(0.6))
                .px(px(14.))
                .py(px(8.))
                .rounded(views::RADIUS_CONTROL)
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .shadow_md()
                .child(views::text(text)),
        )
        .with_priority(views::layers::PRIORITY_TOAST)
        .into_any_element(),
    )
}
