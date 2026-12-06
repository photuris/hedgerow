//! Floating layers: the generic [`modal`] frame, the [`confirm`] question, the
//! [`context_menu`] frame, and [`Pending`], the state of a confirmation that
//! sends a radio command.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Role, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, anchored,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
    },
    deferred, div, point,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::model::DeviceInfo;
use hedgerow_core::session::{Command, ConnState, Guard};

use crate::app::{Close, Ui, connected_node};
use crate::views;

/// Callback run when a floating layer closes or confirms.
type LayerCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// A command awaiting confirmation, bound to the radio it was opened for.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending<T> {
    /// The node id of the radio the dialog was opened on.
    node: String,
    /// What the dialog will send.
    pub action: T,
}

impl<T> Pending<T> {
    /// Opens a confirmation for the radio `shown` that the clicked control was
    /// rendered for. When the session is no longer connected to `shown`,
    /// nothing opens and a toast says so: a dialog never adopts the live radio
    /// in place of the one the user was looking at.
    pub fn open(ui: &mut Ui, shown: &str, action: T, cx: &mut Context<Ui>) -> Option<Self> {
        if ui.connected_node().as_deref() != Some(shown) {
            ui.show_cancelled(cx);

            return None;
        }

        Some(Pending {
            node: shown.to_string(),
            action,
        })
    }

    /// Whether `state` is a connection to the radio this was opened on.
    pub fn is_current(&self, state: &ConnState) -> bool {
        connected_node(state).is_some_and(|node| node == self.node)
    }

    /// Sends `cmd` to the session, which runs it only while it is still
    /// connected to this dialog's radio and `guard` holds.
    pub fn send(&self, ui: &Ui, guard: Guard, cmd: Command) {
        ui.send_guarded(&self.node, guard, cmd);
    }

    /// The current device, if the session is connected to this dialog's radio.
    pub fn device(&self, state: &ConnState) -> Option<DeviceInfo> {
        match state {
            ConnState::Connected(device) if device.node_id == self.node => Some(device.clone()),
            _ => None,
        }
    }
}

/// Configuration for a [`confirm`] dialog.
pub struct ConfirmProps {
    /// Scope element id for this confirmation layer.
    pub scope_id: ElementId,
    /// Deferred paint priority from [`crate::views::layers`].
    pub priority: usize,
    /// The question.
    pub title: String,
    /// The body lines describing what will happen.
    pub lines: Vec<String>,
    /// The verb on the primary button.
    pub confirm_label: String,
    /// When true, the confirm button is disabled unless the session is
    /// connected.
    pub needs_connection: bool,
}

/// A centred dialog over a dimmed backdrop. Closes on `Close` and when the
/// backdrop is clicked; clicks inside stay inside.
pub fn modal(
    scope_id: impl Into<ElementId>,
    priority: usize,
    title: String,
    focus_handle: &FocusHandle,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    body: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let on_close: LayerCallback = Rc::new(on_close);
    let card = modal_card(title, focus_handle, Rc::clone(&on_close), body, cx);

    deferred(modal_scrim(scope_id.into(), on_close).child(card)).with_priority(priority)
}

/// A yes/no question: `props.lines` are the body, `props.confirm_label` names
/// the action as a verb. Enter and the confirm button confirm; `Close`, Cancel,
/// and the backdrop cancel. With `props.needs_connection` the confirm button is
/// disabled unless the session is connected, with tooltip `"Not connected"`.
pub fn confirm(
    props: ConfirmProps,
    ui: &Entity<Ui>,
    focus_handle: &FocusHandle,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    confirm_with_tone(props, false, ui, focus_handle, on_confirm, on_cancel, cx)
}

/// Like [`confirm`], with `destructive` selecting a danger-styled confirm
/// button and attaching a zero-sized `"dialog-confirm-danger"` marker inside
/// `"dialog-buttons"`.
pub fn confirm_with_tone(
    props: ConfirmProps,
    destructive: bool,
    ui: &Entity<Ui>,
    focus_handle: &FocusHandle,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let ConfirmProps {
        scope_id,
        priority,
        title,
        lines,
        confirm_label,
        needs_connection,
    } = props;
    let offline = needs_connection && !matches!(ui.read(cx).state, ConnState::Connected(_));
    let muted = cx.theme().muted_foreground;
    let on_confirm = Rc::new(on_confirm);
    let on_cancel: LayerCallback = Rc::new(on_cancel);
    let confirm_btn = Rc::clone(&on_confirm);
    let confirm_key = Rc::clone(&on_confirm);
    let cancel_btn = Rc::clone(&on_cancel);
    let card_focus = focus_handle.clone();
    let confirm_button = Button::new("dialog-confirm");
    let confirm_button = if destructive {
        confirm_button.danger()
    } else {
        confirm_button.primary()
    };
    let body = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .id("dialog-body")
                .test_support()
                .flex()
                .flex_col()
                .gap(px(6.))
                .text_color(muted)
                .children(
                    lines
                        .into_iter()
                        .enumerate()
                        .map(|(ix, line)| div().id(("dialog-line", ix)).child(views::text(line))),
                ),
        )
        .child(
            div()
                .id("dialog-buttons")
                .test_support()
                .relative()
                .flex()
                .justify_end()
                .gap(px(8.))
                .when(destructive, |d| {
                    d.child(
                        div()
                            .id("dialog-confirm-danger")
                            .test_support()
                            .absolute()
                            .size_0(),
                    )
                })
                .child(views::labelled(
                    Button::new("dialog-cancel")
                        .secondary()
                        .small()
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            cancel_btn(window, cx);
                        }),
                    "Cancel",
                ))
                .child(views::labelled(
                    confirm_button
                        .small()
                        .label(confirm_label.clone())
                        .disabled(offline)
                        .when(offline, |b| b.tooltip("Not connected"))
                        .on_click(move |_, window, cx| {
                            confirm_btn(window, cx);
                        }),
                    confirm_label,
                )),
        );
    let card = modal_card(title, focus_handle, Rc::clone(&on_cancel), body, cx).capture_key_down(
        move |evt, window, cx| {
            if !offline
                && card_focus.contains_focused(window, cx)
                && evt.keystroke.key == "enter"
                && !evt.keystroke.modifiers.modified()
            {
                cx.stop_propagation();
                window.prevent_default();
                confirm_key(window, cx);
            }
        },
    );

    deferred(modal_scrim(scope_id, on_cancel).child(card)).with_priority(priority)
}

/// Full-window dimmed scrim that catches every pointer event and closes its
/// dialog when clicked.
fn modal_scrim(scope_id: ElementId, on_close: LayerCallback) -> impl ParentElement + IntoElement {
    let close_right = Rc::clone(&on_close);

    div()
        .id(scope_id)
        .test_support()
        .occlude()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_close(window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            close_right(window, cx);
        })
}

/// Centred `dialog` card with key context `Modal`, title, scrollable body,
/// focus tracking, and `Close` handling.
fn modal_card(
    title: String,
    focus_handle: &FocusHandle,
    on_close: LayerCallback,
    body: impl IntoElement,
    cx: &App,
) -> impl InteractiveElement + IntoElement {
    let theme = cx.theme();
    let scrim = theme.overlay;
    let bg = theme.popover;
    let border = theme.border;

    div()
        .id("overlay")
        .test_support()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(scrim)
        .child(
            div()
                .id("dialog")
                .test_support()
                .role(Role::Dialog)
                .aria_label(title.clone())
                .key_context("Modal")
                .track_focus(focus_handle)
                .on_action(move |_: &Close, window, cx| {
                    on_close(window, cx);
                })
                .occlude()
                .w(px(460.))
                .max_w(relative(0.92))
                .max_h(relative(0.88))
                .flex()
                .flex_col()
                .bg(bg)
                .border_1()
                .border_color(border)
                .rounded(views::RADIUS_CARD)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .w_full()
                        .max_h(relative(0.88))
                        .overflow_y_scrollbar()
                        .p(px(14.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(
                            div()
                                .id("dialog-title")
                                .test_support()
                                .text_size(views::TEXT_TITLE)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(views::text(title)),
                        )
                        .child(body),
                ),
        )
}

/// A right-click menu at viewport position `at`, kept inside the window:
/// a transparent backdrop closes it on any click or right-click, `Close`
/// closes it, and `items` are its menu entries.
pub fn context_menu(
    scope_id: impl Into<ElementId>,
    priority: usize,
    at: (f64, f64),
    focus_handle: &FocusHandle,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    items: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let (x, y) = at;
    let theme = cx.theme();
    let bg = theme.background;
    let border = theme.border;
    let on_close = Rc::new(on_close);
    let close_right = Rc::clone(&on_close);
    let close_action = Rc::clone(&on_close);

    deferred(
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("menu-backdrop")
                    .test_support()
                    .occlude()
                    .absolute()
                    .inset_0()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_close(window, cx);
                    })
                    .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                        cx.stop_propagation();
                        close_right(window, cx);
                    }),
            )
            .child(
                anchored()
                    .position(point(px(x as f32), px(y as f32)))
                    .snap_to_window()
                    .child(
                        div()
                            .id(scope_id.into())
                            .test_support()
                            .role(Role::Menu)
                            .track_focus(focus_handle)
                            .on_action(move |_: &Close, window, cx| {
                                close_action(window, cx);
                            })
                            .occlude()
                            .min_w(px(150.))
                            .p(px(4.))
                            .flex()
                            .flex_col()
                            .bg(bg)
                            .border_1()
                            .border_color(border)
                            .rounded(views::RADIUS_CONTROL)
                            .shadow_md()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .children(items),
                    ),
            ),
    )
    .with_priority(priority)
}
