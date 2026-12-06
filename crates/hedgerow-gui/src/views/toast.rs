//! The transient notice shown for session `Notice` updates and user feedback.

use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _,
    assets::IconName as AssetIconName,
    component::{ActiveTheme as _, Sizable as _},
    deferred, div, px, relative,
};

use crate::app::Ui;
use crate::views;

/// Visual outcome severity for a transient toast notice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "tone variants constructed by session and command callers"
)]
pub enum StatusTone {
    /// Informational notice.
    #[default]
    Info,
    /// Completed action confirmation.
    Success,
    /// Non-fatal caution or cancellation.
    Warning,
    /// Failure or rejected command.
    Error,
}

/// Renders a passive bottom-right toast with a 3 px left status stripe, a
/// leading semantic icon, and a zero-sized tone marker at priority 5. Takes no
/// focus and no input.
pub fn render_toned(text: String, tone: StatusTone, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (stripe_color, icon_name, marker_id) = match tone {
        StatusTone::Info => (theme.info, AssetIconName::Info, "toast-info"),
        StatusTone::Success => (theme.success, AssetIconName::CircleCheck, "toast-success"),
        StatusTone::Warning => (theme.warning, AssetIconName::TriangleAlert, "toast-warning"),
        StatusTone::Error => (theme.danger, AssetIconName::CircleAlert, "toast-error"),
    };

    deferred(
        div()
            .id("toast")
            .test_support()
            .absolute()
            .right(views::GUTTER)
            .bottom(views::GUTTER)
            .max_w(relative(0.6))
            .flex()
            .items_stretch()
            .overflow_hidden()
            .rounded(views::RADIUS_CONTROL)
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .child(div().id(marker_id).test_support().absolute().size_0())
            .child(div().flex_none().w(px(3.)).bg(stripe_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        views::extra_icon(icon_name)
                            .with_size(px(15.))
                            .text_color(stripe_color),
                    )
                    .child(div().flex_1().min_w_0().child(views::text(text))),
            ),
    )
    .with_priority(views::layers::PRIORITY_TOAST)
    .into_any_element()
}

/// Passive bottom-right toast drawn at priority 5; `None` while there is no
/// notice. Takes no focus and no input.
pub fn render(ui: &Entity<Ui>, cx: &App) -> Option<AnyElement> {
    let text = ui.read(cx).toast.clone()?;

    Some(render_toned(text, StatusTone::Info, cx))
}
