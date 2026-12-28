//! The Channels tab: the stored channel slots, and a form to add one.

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Styled as _, Subscription,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, IndexPath, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        scroll::ScrollableElement as _,
        select::{Select, SelectEvent, SelectState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::model::Channel;
use hedgerow_core::session::{Command, ConnState, Guard};
use hedgerow_core::text::{self, PUBLIC_CHANNEL_SECRET, hashtag_secret};

use super::device::current_device;
use super::{SelectOption, action_row, row_label, setting_row};
use crate::app::{Ui, connected_node};
use crate::format;
use crate::views::{
    self,
    confirm::{ConfirmProps, Pending},
    input::{Ownership, ValueSync},
    layers::{LayerStack, PRIORITY_CHANNEL},
};

const ACTIONS_WIDTH: Pixels = px(152.);
const TABLE_MIN_WIDTH: Pixels = px(672.);

/// Most bytes a channel name can use.
const MAX_NAME_BYTES: usize = 31;

/// Channel slots assumed when the device does not report its capacity.
const DEFAULT_MAX_CHANNELS: u8 = 8;

/// What the key of a new channel comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewKind {
    /// A key derived from the `#name`.
    Hashtag,
    /// A key chosen by the user.
    Private,
}

/// The lowest unused slot in `1..max`; slot 0 is never offered.
fn next_free_slot(used: &[u8], max: u8) -> Option<u8> {
    (1..max).find(|slot| !used.contains(slot))
}

/// `Public`, `Hashtag` (the key derives from the name), or `Private`.
fn channel_kind(ch: &Channel) -> &'static str {
    if ch.secret == PUBLIC_CHANNEL_SECRET {
        "Public"
    } else if hashtag_secret(&ch.name).is_ok_and(|secret| secret == ch.secret) {
        "Hashtag"
    } else {
        "Private"
    }
}

/// Turns what the user typed into a hashtag channel name: trimmed, with a
/// leading `#` added when missing.
fn normalize_hashtag(input: &str) -> Result<String, String> {
    let input = input.trim();
    let body = input.strip_prefix('#').unwrap_or(input);

    if body.is_empty() {
        return Err("Enter a channel name".to_string());
    }

    let name = format!("#{body}");

    if name.len() > MAX_NAME_BYTES {
        return Err(format!(
            "A channel name is at most {MAX_NAME_BYTES} bytes, this one has {}",
            name.len()
        ));
    }

    Ok(name)
}

/// Builds the channel the add form asks for, in the lowest free slot of
/// `existing`.
fn build_channel(
    kind: NewKind,
    name: &str,
    key: &str,
    existing: &[Channel],
    max: u8,
) -> Result<Channel, String> {
    let used: Vec<u8> = existing.iter().map(|c| c.idx).collect();
    let idx = next_free_slot(&used, max).ok_or_else(|| "No free channel slots".to_string())?;
    let name = match kind {
        NewKind::Hashtag => normalize_hashtag(name)?,
        NewKind::Private => {
            let name = name.trim();

            if name.is_empty() || name.len() > MAX_NAME_BYTES {
                return Err(format!("A channel name is 1 to {MAX_NAME_BYTES} bytes"));
            }

            name.to_string()
        }
    };

    if existing.iter().any(|c| c.name == name) {
        return Err(format!("Already have a channel named {name}"));
    }

    let secret = match kind {
        NewKind::Hashtag => hashtag_secret(&name).map_err(|e| e.to_string())?,
        NewKind::Private => {
            text::parse_secret(key).map_err(|_| "The key must be 32 hex characters".to_string())?
        }
    };

    Ok(Channel { idx, name, secret })
}

/// Whether the stored slot of `pending` still holds the channel (its secret)
/// the dialog asked about.
fn slot_holds(ui: &Ui, pending: &Pending<Channel>) -> bool {
    let Some(node) = ui.connected_node() else {
        return false;
    };

    ui.store.channels(&node).is_ok_and(|channels| {
        channels
            .iter()
            .any(|c| c.idx == pending.action.idx && c.secret == pending.action.secret)
    })
}

/// Builds the channel kind options for the add-channel select control.
fn kind_options() -> Vec<SelectOption<NewKind>> {
    vec![
        SelectOption {
            value: NewKind::Hashtag,
            label: "Hashtag".into(),
        },
        SelectOption {
            value: NewKind::Private,
            label: "Private".into(),
        },
    ]
}

/// The stored channels and the add form.
pub struct Channels {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Shell root focus handle restored when a confirmation closes.
    shell_focus: FocusHandle,
    /// Slot indices whose secret keys are currently revealed.
    shown: Vec<u8>,
    /// Pending channel removal confirmation, cleared if the session leaves its
    /// radio.
    removing: Option<Pending<Channel>>,
    /// Focus handle for the open removal confirmation, dropped when closed.
    remove_focus: Option<FocusHandle>,
    /// Mounted add-channel form keyed by the connected radio's node id so a
    /// draft made for one radio is dropped when the session moves to another.
    add_form: (Option<String>, Entity<AddChannel>),
    /// Subscription observing [`Ui`] for connection and store updates.
    _subscription: Subscription,
}

impl Channels {
    /// Creates the Channels tab view and mounts an [`AddChannel`] form bound to
    /// the currently connected radio (if any).
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Channels {
        let drawn = connected_node(&ui.read(cx).state);
        let add_form = (
            drawn.clone(),
            cx.new(|cx| AddChannel::new(ui.clone(), drawn, window, cx)),
        );
        let subscription = cx.observe_in(&ui, window, |this, ui, window, cx| {
            let state = ui.read(cx).state.clone();

            if this
                .removing
                .as_ref()
                .is_some_and(|pending| !pending.is_current(&state))
            {
                this.close_remove(window, cx);
            }

            this.sync_add_form(window, cx);
            cx.notify();
        });

        Channels {
            ui,
            layers,
            shell_focus,
            shown: Vec::new(),
            removing: None,
            remove_focus: None,
            add_form,
            _subscription: subscription,
        }
    }

    /// Remounts the add-channel form whenever the connected radio changes so a
    /// draft never crosses connections or nodes.
    fn sync_add_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drawn = connected_node(&self.ui.read(cx).state);

        if self.add_form.0 != drawn {
            let view = cx.new(|cx| AddChannel::new(self.ui.clone(), drawn.clone(), window, cx));

            self.add_form = (drawn, view);
        }
    }

    /// Removes any open confirmation focus handle from [`LayerStack`] and
    /// returns whether one was active.
    pub fn clear_layers(&self) -> bool {
        if let Some(handle) = &self.remove_focus {
            self.layers.remove(handle);

            return true;
        }

        false
    }

    /// Opens the remove-channel confirmation bound to `pending`.
    fn open_remove(
        &mut self,
        pending: Pending<Channel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.remove_focus.take() {
            self.layers.remove(&old);
        }

        let handle = cx.focus_handle();

        self.layers.push(PRIORITY_CHANNEL, handle.clone());
        window.focus(&handle, cx);
        self.removing = Some(pending);
        self.remove_focus = Some(handle);
        cx.notify();
    }

    /// Closes the remove-channel confirmation, drops its focus handle, and
    /// restores focus via [`LayerStack::apply_net`].
    fn close_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.removing = None;

        if let Some(old) = self.remove_focus.take() {
            self.layers.remove(&old);
            self.layers.apply_net(&self.shell_focus, window, cx);
        }

        cx.notify();
    }
}

impl Drop for Channels {
    fn drop(&mut self) {
        if let Some(handle) = self.remove_focus.take() {
            self.layers.remove(&handle);
        }
    }
}

impl Render for Channels {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_add_form(window, cx);

        if let Some(handle) = &self.remove_focus {
            self.layers.push(PRIORITY_CHANNEL, handle.clone());
        }

        let (channels, drawn, connected) = {
            let ui = self.ui.read(cx);
            let channels = ui.cached_channels();
            // The radio these rows are drawn for; Remove opens a dialog for it only.
            let drawn = connected_node(&ui.state);
            let connected = matches!(ui.state, ConnState::Connected(_));

            (channels, drawn, connected)
        };
        let title = if connected {
            None
        } else {
            Some("Not connected")
        };
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let hover_bg = theme.list_hover;
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let confirm_layer: Option<AnyElement> =
            if let (Some(pending), Some(focus_handle)) = (&self.removing, &self.remove_focus) {
                let ch = &pending.action;
                let mut lines = vec![format!("Remove channel {} from slot {}?", ch.name, ch.idx)];

                if ch.idx == 0 {
                    lines.push("Slot 0 is the Public channel by convention.".to_string());
                }

                let pending_confirm = pending.clone();
                let view_confirm = cx.entity().clone();
                let view_cancel = cx.entity().clone();

                Some(
                    views::confirm::confirm_with_tone(
                        ConfirmProps {
                            scope_id: "layer-channel".into(),
                            priority: PRIORITY_CHANNEL,
                            title: "Remove channel".to_string(),
                            lines,
                            confirm_label: "Remove".to_string(),
                            needs_connection: true,
                        },
                        true,
                        &self.ui,
                        focus_handle,
                        move |window, cx| {
                            let pending_confirm = pending_confirm.clone();

                            view_confirm.update(cx, |this, cx| {
                                this.close_remove(window, cx);
                                this.ui.update(cx, |ui, cx| {
                                    if !pending_confirm.is_current(&ui.state)
                                        || !slot_holds(ui, &pending_confirm)
                                    {
                                        ui.show_cancelled(cx);

                                        return;
                                    }

                                    pending_confirm.send(
                                        ui,
                                        Guard::ChannelSlot {
                                            idx: pending_confirm.action.idx,
                                            secret: Some(pending_confirm.action.secret),
                                        },
                                        Command::ClearChannel(pending_confirm.action.idx),
                                    );
                                });
                            });
                        },
                        move |window, cx| {
                            view_cancel.update(cx, |this, cx| this.close_remove(window, cx));
                        },
                        cx,
                    )
                    .into_any_element(),
                )
            } else {
                None
            };
        let empty = channels.is_empty();

        div()
            .id("settings-channels")
            .test_support()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .when(empty, |d| {
                        d.child(
                            div()
                                .id("channels-empty")
                                .test_support()
                                .px(px(10.))
                                .pt(px(2.))
                                .pb(px(4.))
                                .text_size(views::TEXT_CAPTION)
                                .text_color(muted)
                                .child(views::text("No channels yet")),
                        )
                    })
                    .when(!empty, |d| {
                        d.child(
                            div()
                                .id("channels-table-head")
                                .test_support()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .px(px(8.))
                                .min_w(TABLE_MIN_WIDTH)
                                .min_h(views::ROW_H)
                                .bg(bg)
                                .border_b_1()
                                .border_color(border)
                                .text_size(views::TEXT_EYEBROW)
                                .text_color(muted)
                                .child(
                                    div()
                                        .w(px(32.))
                                        .flex_none()
                                        .flex()
                                        .justify_end()
                                        .child(views::text("Slot")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(120.))
                                        .truncate()
                                        .child(views::text("Name")),
                                )
                                .child(div().w(px(76.)).flex_none().child(views::text("Kind")))
                                .child(div().w(px(240.)).flex_none().child(views::text("Key")))
                                .child(div().flex_none().w(ACTIONS_WIDTH)),
                        )
                        .children(channels.iter().map(|ch| {
                            let idx = ch.idx;
                            let slot = usize::from(idx);
                            let revealed = self.shown.contains(&idx);
                            let key = text::to_hex(&ch.secret);
                            let copy_key = key.clone();
                            let kind = channel_kind(ch);
                            let kind_accent = match kind {
                                "Public" => theme.green,
                                "Hashtag" => theme.blue,
                                _ => theme.magenta,
                            };
                            let kind_pill = format::pill_colors(kind_accent, bg);
                            let name = ch.name.clone();
                            let removed = ch.clone();
                            let ui_copy = self.ui.clone();
                            let drawn = drawn.clone();
                            let toggle_label = if revealed { "Hide" } else { "Show" };
                            let shown_key = if revealed {
                                key
                            } else {
                                "••••••••".to_string()
                            };

                            div()
                                .id(("channel-row", slot))
                                .test_support()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .px(px(8.))
                                .min_w(TABLE_MIN_WIDTH)
                                .min_h(views::ROW_H)
                                .border_b_1()
                                .border_color(border)
                                .hover(move |s| s.bg(hover_bg))
                                .child(
                                    div()
                                        .w(px(32.))
                                        .flex_none()
                                        .flex()
                                        .justify_end()
                                        .text_size(views::TEXT_CAPTION)
                                        .text_color(muted)
                                        .child(views::text(idx.to_string())),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(120.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(views::text(name)),
                                )
                                .child(
                                    div().w(px(76.)).flex_none().flex().items_center().child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded_full()
                                            .bg(kind_pill.bg)
                                            .text_size(views::TEXT_EYEBROW)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(kind_pill.fg)
                                            .child(views::text(kind)),
                                    ),
                                )
                                .child(
                                    div()
                                        .w(px(240.))
                                        .flex_none()
                                        .font_family(mono.clone())
                                        .text_size(views::TEXT_CAPTION)
                                        .text_color(muted)
                                        .child(views::text(shown_key)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .w(ACTIONS_WIDTH)
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(8.))
                                        .child(views::labelled(
                                            Button::new(("channel-toggle", slot))
                                                .text()
                                                .xsmall()
                                                .text_size(views::TEXT_CAPTION)
                                                .text_color(muted)
                                                .label(toggle_label)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(at) =
                                                        this.shown.iter().position(|i| *i == idx)
                                                    {
                                                        this.shown.remove(at);
                                                    } else {
                                                        this.shown.push(idx);
                                                    }

                                                    cx.notify();
                                                })),
                                            toggle_label,
                                        ))
                                        .child(views::labelled(
                                            Button::new(("channel-copy", slot))
                                                .text()
                                                .xsmall()
                                                .text_size(views::TEXT_CAPTION)
                                                .text_color(muted)
                                                .label("Copy")
                                                .on_click(move |_, _, cx| {
                                                    ui_copy.update(cx, |ui, cx| {
                                                        ui.copy(&copy_key, cx)
                                                    });
                                                }),
                                            "Copy",
                                        ))
                                        .child(views::labelled(
                                            Button::new(("channel-remove", slot))
                                                .danger()
                                                .outline()
                                                .xsmall()
                                                .label("Remove")
                                                .disabled(!connected)
                                                .when_some(title, |b, tip| b.tooltip(tip))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        if let Some(node) = &drawn {
                                                            let pending =
                                                                this.ui.update(cx, |ui, cx| {
                                                                    Pending::open(
                                                                        ui,
                                                                        node,
                                                                        removed.clone(),
                                                                        cx,
                                                                    )
                                                                });

                                                            if let Some(pending) = pending {
                                                                this.open_remove(
                                                                    pending, window, cx,
                                                                );
                                                            }
                                                        }
                                                    },
                                                )),
                                            "Remove",
                                        )),
                                )
                        }))
                    })
                    .overflow_x_scrollbar(),
            )
            .child(self.add_form.1.clone())
            .when_some(confirm_layer, |d, layer| d.child(layer))
    }
}

/// The form that adds a hashtag or private channel on the radio `node`, the
/// one the session was connected to when the form was mounted.
struct AddChannel {
    /// Shared application state.
    ui: Entity<Ui>,
    /// The node id this form was mounted for.
    node: Option<String>,
    /// Whether the new channel derives its key from `#name` or uses a key.
    kind: NewKind,
    /// Current channel name text.
    name: String,
    /// Current private key hex text.
    key: String,
    /// Validation error shown under the form, if any.
    error: Option<String>,
    /// Select state for the channel kind dropdown.
    kind_select: Entity<SelectState<Vec<SelectOption<NewKind>>>>,
    /// Single-line input state for the channel name.
    name_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `name_input`.
    name_sync: ValueSync,
    /// Single-line input state for the private channel key.
    key_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `key_input`.
    key_sync: ValueSync,
    /// Subscriptions to `ui` and the form controls.
    _subscriptions: Vec<Subscription>,
}

impl AddChannel {
    /// Creates a fresh add-channel form bound to `node`.
    fn new(
        ui: Entity<Ui>,
        node: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AddChannel {
        let kind_select =
            cx.new(|cx| SelectState::new(kind_options(), Some(IndexPath::new(0)), window, cx));
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("#name"));
        let key_input = cx.new(|cx| InputState::new(window, cx).placeholder("32 hex characters"));
        let (name_sync, name_subs) = views::input::observe_value(
            &name_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.name = value;
                cx.notify();
            },
        );
        let (key_sync, key_subs) = views::input::observe_value(
            &key_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.key = value;
                cx.notify();
            },
        );
        let sub_kind = cx.subscribe_in(
            &kind_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<NewKind>>>, window, cx| {
                if let SelectEvent::Confirm(Some(new_kind)) = event
                    && this.kind != *new_kind
                {
                    this.kind = *new_kind;
                    this.error = None;

                    let placeholder = if this.kind == NewKind::Hashtag {
                        "#name"
                    } else {
                        "Name"
                    };

                    this.name_input.update(cx, |input, cx| {
                        input.set_placeholder(placeholder, window, cx);
                    });
                    cx.notify();
                }
            },
        );
        let observe_ui = cx.observe(&ui, |_, _, cx| cx.notify());
        let mut subscriptions = vec![observe_ui, sub_kind];

        subscriptions.extend(name_subs);
        subscriptions.extend(key_subs);

        AddChannel {
            ui,
            node,
            kind: NewKind::Hashtag,
            name: String::new(),
            key: String::new(),
            error: None,
            kind_select,
            name_input,
            name_sync,
            key_input,
            key_sync,
            _subscriptions: subscriptions,
        }
    }

    /// Generates 16 random bytes into the private key field, or reports any OS
    /// randomness error in a toast.
    fn generate_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut bytes = [0u8; 16];

        match getrandom::fill(&mut bytes) {
            Ok(()) => {
                let hex = text::to_hex(&bytes);

                self.key = hex.clone();
                self.key_sync.set_value(&self.key_input, hex, window, cx);
                cx.notify();
            }
            Err(e) => {
                self.ui.update(cx, |ui, cx| {
                    ui.show_toast(format!("Could not generate a key: {e}"), cx);
                });
            }
        }
    }

    /// Validates the form against the mounted node's channels and sends
    /// `Command::SetChannel` guarded on the node and empty target slot.
    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The session refuses the write if the radio, or the chosen slot,
        // changed since the form was mounted.
        let Some(node) = self.node.clone() else {
            return;
        };
        let name = self.name_input.read(cx).value().to_string();
        let key = self.key_input.read(cx).value().to_string();
        let (channels, max) = {
            let ui = self.ui.read(cx);
            let channels = ui.store.channels(&node).unwrap_or_else(|e| {
                tracing::warn!("list channels: {e}");
                Vec::new()
            });
            let max = current_device(ui)
                .filter(|d| d.node_id == node)
                .and_then(|d| d.max_channels)
                .unwrap_or(DEFAULT_MAX_CHANNELS);

            (channels, max)
        };

        match build_channel(self.kind, &name, &key, &channels, max) {
            Ok(channel) => {
                self.error = None;
                self.name.clear();
                self.key.clear();
                self.name_sync
                    .set_value(&self.name_input, String::new(), window, cx);
                self.key_sync
                    .set_value(&self.key_input, String::new(), window, cx);
                self.ui.read(cx).send_guarded(
                    &node,
                    Guard::ChannelSlot {
                        idx: channel.idx,
                        secret: None,
                    },
                    Command::SetChannel(channel),
                );
                cx.notify();
            }
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }
}

impl Render for AddChannel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connected = matches!(self.ui.read(cx).state, ConnState::Connected(_));
        let title = if connected {
            None
        } else {
            Some("Not connected")
        };
        let derived = (self.kind == NewKind::Hashtag)
            .then(|| normalize_hashtag(&self.name).ok())
            .flatten()
            .and_then(|n| hashtag_secret(&n).ok())
            .map(|secret| text::to_hex(&secret));
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;

        div()
            .id("add-channel")
            .test_support()
            .flex()
            .flex_col()
            .child(
                div()
                    .mt(px(16.))
                    .mb(px(8.))
                    .text_size(views::TEXT_BODY)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(views::text("Add channel")),
            )
            .child(
                setting_row(cx).child(row_label("Kind")).child(
                    div().flex_1().min_w_0().child(
                        Select::new(&self.kind_select)
                            .id("new-kind")
                            .accessibility_label("Kind")
                            .small()
                            .w_full(),
                    ),
                ),
            )
            .child(
                setting_row(cx).child(row_label("Name")).child(
                    Input::new(&self.name_input)
                        .id("new-name")
                        .aria_label("Name")
                        .small()
                        .flex_1()
                        .min_w_0(),
                ),
            )
            .when(self.kind == NewKind::Private, |d| {
                d.child(
                    setting_row(cx)
                        .child(row_label("Key"))
                        .child(
                            Input::new(&self.key_input)
                                .id("new-key")
                                .aria_label("Key")
                                .small()
                                .flex_1()
                                .min_w_0(),
                        )
                        .child(views::labelled(
                            Button::new("new-key-generate")
                                .secondary()
                                .small()
                                .h(views::CONTROL_H)
                                .label("Generate")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_key(window, cx);
                                })),
                            "Generate",
                        )),
                )
            })
            .when_some(derived, |d, derived| {
                d.child(
                    div()
                        .id("new-derived-key")
                        .test_support()
                        .px(px(10.))
                        .pt(px(2.))
                        .pb(px(4.))
                        .text_size(views::TEXT_CAPTION)
                        .text_color(muted)
                        .child(views::text(format!("Key: {derived}"))),
                )
            })
            .child(
                action_row().child(views::labelled(
                    Button::new("channel-add")
                        .primary()
                        .small()
                        .h(views::CONTROL_H)
                        .label("Add")
                        .disabled(!connected)
                        .when_some(title, |b, tip| b.tooltip(tip))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add(window, cx);
                        })),
                    "Add",
                )),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .id("channel-error")
                        .test_support()
                        .px(px(10.))
                        .py(px(2.))
                        .text_size(views::TEXT_CAPTION)
                        .text_color(danger)
                        .child(views::text(e)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A channel in `idx` called `name` with a secret of `fill`s.
    fn channel(idx: u8, name: &str, fill: u8) -> Channel {
        Channel {
            idx,
            name: name.to_string(),
            secret: [fill; 16],
        }
    }

    mod next_free_slot {
        use super::*;

        #[test]
        fn should_pick_the_lowest_free_slot() {
            assert_eq!(next_free_slot(&[0, 1, 3], 8), Some(2));
        }

        #[test]
        fn should_never_offer_slot_zero() {
            assert_eq!(next_free_slot(&[], 8), Some(1));
            assert_eq!(next_free_slot(&[5], 8), Some(1));
        }

        #[test]
        fn should_be_none_when_every_slot_below_max_is_used() {
            assert_eq!(next_free_slot(&[0, 1, 2], 3), None);
            assert_eq!(next_free_slot(&[], 1), None);
        }

        #[test]
        fn should_ignore_slots_at_or_above_max() {
            assert_eq!(next_free_slot(&[1, 2], 3), None);
            assert_eq!(next_free_slot(&[1, 7], 3), Some(2));
        }
    }

    mod channel_kind {
        use super::*;

        #[test]
        fn should_recognise_the_public_channel() {
            let public = Channel {
                idx: 0,
                name: "Public".to_string(),
                secret: PUBLIC_CHANNEL_SECRET,
            };

            assert_eq!(channel_kind(&public), "Public");
        }

        #[test]
        fn should_recognise_a_key_derived_from_the_name() {
            let ch = Channel {
                idx: 1,
                name: "#test".to_string(),
                secret: hashtag_secret("#test").unwrap(),
            };

            assert_eq!(channel_kind(&ch), "Hashtag");
        }

        #[test]
        fn should_call_a_hashtag_name_with_another_key_private() {
            assert_eq!(channel_kind(&channel(1, "#test", 7)), "Private");
        }

        #[test]
        fn should_call_any_other_channel_private() {
            assert_eq!(channel_kind(&channel(2, "Family", 9)), "Private");
        }
    }

    mod normalize_hashtag {
        use super::*;

        #[test]
        fn should_add_a_missing_hash() {
            assert_eq!(normalize_hashtag("test").as_deref(), Ok("#test"));
        }

        #[test]
        fn should_keep_an_existing_hash_and_trim() {
            assert_eq!(normalize_hashtag("  #test ").as_deref(), Ok("#test"));
        }

        #[test]
        fn should_reject_an_empty_name() {
            assert!(normalize_hashtag("").is_err());
            assert!(normalize_hashtag("  # ").is_err());
        }

        #[test]
        fn should_reject_a_name_over_31_bytes() {
            assert!(normalize_hashtag(&"a".repeat(30)).is_ok());
            assert!(normalize_hashtag(&"a".repeat(31)).is_err());
        }
    }

    mod build_channel {
        use super::*;

        #[test]
        fn should_derive_the_key_of_a_hashtag_in_the_lowest_free_slot() {
            let existing = [channel(0, "Public", 1), channel(2, "#x", 2)];
            let built = build_channel(NewKind::Hashtag, "smoke", "", &existing, 8).unwrap();

            assert_eq!(built.idx, 1);
            assert_eq!(built.name, "#smoke");
            assert_eq!(built.secret, hashtag_secret("#smoke").unwrap());
        }

        #[test]
        fn should_use_the_pasted_key_of_a_private_channel() {
            let key = "00112233445566778899aabbccddeeff";
            let built = build_channel(NewKind::Private, " Family ", key, &[], 8).unwrap();

            assert_eq!(built.name, "Family");
            assert_eq!(text::to_hex(&built.secret), key);
        }

        #[test]
        fn should_refuse_when_no_slot_is_free() {
            let existing = [channel(0, "Public", 1), channel(1, "#a", 2)];

            assert_eq!(
                build_channel(NewKind::Hashtag, "b", "", &existing, 2)
                    .err()
                    .as_deref(),
                Some("No free channel slots")
            );
        }

        #[test]
        fn should_refuse_a_name_that_is_already_stored() {
            let existing = [channel(0, "Public", 1), channel(1, "#test", 2)];

            assert_eq!(
                build_channel(NewKind::Hashtag, "test", "", &existing, 8)
                    .err()
                    .as_deref(),
                Some("Already have a channel named #test")
            );
        }

        #[test]
        fn should_refuse_a_private_key_that_is_not_32_hex_characters() {
            assert!(build_channel(NewKind::Private, "Family", "abc", &[], 8).is_err());
        }
    }
}
