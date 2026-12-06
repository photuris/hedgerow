//! The message box under a conversation.

use gpui_kit::{
    App, AppContext as _, Context, Entity, EntityInputHandler as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, Textarea, TextareaState},
    },
    div,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::model::{DeviceInfo, ThreadId};
use hedgerow_core::session::{Command, ConnState, Guard};
use hedgerow_core::text;

use crate::app::{ChatTarget, Ui, View};
use crate::views::{
    self,
    input::{Ownership, ValueSync},
    layers::LayerStack,
};

/// Maximum outer height of the auto-growing composer textarea, in pixels.
const COMPOSER_MAX_H: f32 = 140.;

/// Vertical padding plus 1 px top/bottom border of a small kit `Textarea`.
const TEXTAREA_CHROME_PX: f32 = 6.;

/// Visual tier for the composer's LoRa byte-budget micro-meter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeterLevel {
    /// Within comfortable budget or empty.
    Normal,
    /// At or above 85% of the byte budget, still within the limit.
    Warn,
    /// Over the byte budget.
    Over,
}

/// Maps `(used, max)` message bytes to a [`MeterLevel`].
///
/// Returns [`MeterLevel::Over`] whenever `used > max` (including `max == 0 &&
/// used > 0`), [`MeterLevel::Normal`] when `used == 0`, [`MeterLevel::Warn`]
/// when `used * 100 >= max * 85` (and `used <= max`), and
/// [`MeterLevel::Normal`] otherwise.
pub(crate) fn meter_level(used: usize, max: usize) -> MeterLevel {
    if used > max {
        MeterLevel::Over
    } else if used == 0 {
        MeterLevel::Normal
    } else if used.saturating_mul(100) >= max.saturating_mul(85) {
        MeterLevel::Warn
    } else {
        MeterLevel::Normal
    }
}

/// What a send from the composer needs to stay true: the node and, for a
/// channel thread, the secret in its slot, as the chat was opened with them.
#[derive(Clone, PartialEq)]
struct Target {
    /// The thread the text goes to.
    thread: ThreadId,
    /// The node the chat belongs to.
    node: Option<String>,
    /// The secret the thread's channel slot held when the chat opened.
    secret: Option<[u8; 16]>,
}

impl Target {
    /// What the session must still find when the send runs.
    fn guard(&self) -> Guard {
        match self.thread {
            ThreadId::Channel(idx) => Guard::ChannelSlot {
                idx,
                secret: self.secret,
            },
            ThreadId::Contact(_) => Guard::Node,
        }
    }
}

/// Returns the connected device's report from `ui`, or `None` unless the UI is
/// connected.
fn connected_device(ui: &Ui) -> Option<DeviceInfo> {
    match &ui.state {
        ConnState::Connected(device) => Some(device.clone()),
        _ => None,
    }
}

/// Sends the composer's current text to `target`. Reads the textarea entity, the
/// connection, and the device name now, not what the last render saw: an Enter
/// can arrive before the render that follows an edit. Does nothing when not
/// connected, when the text is blank, or when it is too long. The session
/// refuses the send if the radio or the channel changed meanwhile.
fn send_current(
    ui: &Entity<Ui>,
    target: &Target,
    input: &Entity<TextareaState>,
    sync: &ValueSync,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let sent = {
        let ui = ui.read(cx);
        let (Some(device), Some(node)) = (connected_device(ui), &target.node) else {
            return false;
        };
        let thread = &target.thread;
        let body = input.read(cx).value().trim().to_string();

        if body.is_empty() || body.len() > text::max_text_bytes(thread, &device.name) {
            return false;
        }

        ui.send_guarded(
            node,
            target.guard(),
            Command::SendText {
                thread: thread.clone(),
                text: body,
            },
        );
        true
    };

    if sent {
        sync.set_textarea_value(input, String::new(), window, cx);
    }

    sent
}

/// Multiline input with a byte counter. Enter sends, Shift+Enter inserts a
/// newline; disabled unless the session is connected. The draft belongs to
/// `node` and `secret`, so its parent remounts it whenever they change.
pub struct Composer {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Thread, node, and channel secret this composer sends to.
    target: Target,
    /// Per-thread draft key (`ChatTarget::key`) into [`Ui`]'s draft map.
    draft_key: String,
    /// Whether this composer is still mounted; retired on unmount so delayed
    /// change notifications never overwrite a newer composer's draft.
    active: bool,
    /// Multi-line kit textarea state owning the draft text.
    input: Entity<TextareaState>,
    /// Sync handle keeping programmatic clears from echoing back as edits.
    input_sync: ValueSync,
    /// Live copy of the textarea's value for the byte counter and Send state.
    text: String,
    /// Last connection state applied to the textarea placeholder.
    last_connected: bool,
    /// Subscriptions to `ui` and `input`.
    _subscriptions: Vec<Subscription>,
}

impl Composer {
    /// Creates a fresh composer bound to `target`, seeds it from any saved
    /// per-thread draft, and focuses its textarea on mount unless an input
    /// layer is above it or the active chat target has changed.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        target: ChatTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Composer {
        let draft_key = target.key();
        let initial_draft = ui.read(cx).draft(&draft_key);
        let connected = connected_device(ui.read(cx)).is_some();
        let placeholder = if connected {
            "Message"
        } else {
            "Not connected"
        };
        let line_height = f32::from(window.rem_size()) * 1.25;
        let max_rows = ((COMPOSER_MAX_H - TEXTAREA_CHROME_PX) / line_height)
            .floor()
            .max(1.0) as usize;
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, max_rows)
                .soft_wrap(true)
                .submit_on_enter(true)
                .placeholder(placeholder)
                .default_value(initial_draft.clone())
        });
        let mounted = input.downgrade();
        let focus_ui = ui.clone();
        let focus_target = target.clone();

        window.on_next_frame(move |window, cx| {
            let current = {
                let ui = focus_ui.read(cx);

                ui.view == View::Thread(focus_target.thread.clone())
                    && ChatTarget::of(&ui.store, ui.node.clone(), focus_target.thread.clone())
                        == focus_target
            };

            if layers.top().is_none()
                && current
                && let Some(input) = mounted.upgrade()
            {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        });

        let (input_sync, value_subs) = views::input::observe_textarea_value(
            &input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                if !this.active {
                    return;
                }

                this.text = value.clone();
                this.ui
                    .update(cx, |ui, _| ui.set_draft(this.draft_key.clone(), value));
                cx.notify();
            },
        );
        let sub_enter = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    shift,
                    secondary: _,
                } = event
                {
                    if *shift {
                        return;
                    }

                    let composing = input.update(cx, |state, cx| {
                        state.marked_text_range(window, cx).is_some()
                    });

                    if composing {
                        return;
                    }

                    this.send(window, cx);
                }
            },
        );
        let observe_ui = cx.observe_in(&ui, window, |this, ui, window, cx| {
            let connected = connected_device(ui.read(cx)).is_some();

            if connected != this.last_connected {
                this.last_connected = connected;

                let placeholder = if connected {
                    "Message"
                } else {
                    "Not connected"
                };

                this.input.update(cx, |state, cx| {
                    state.set_placeholder(placeholder, window, cx);
                });
            }

            cx.notify();
        });
        let mut subscriptions = vec![sub_enter, observe_ui];

        subscriptions.extend(value_subs);

        Composer {
            ui,
            target: Target {
                thread: target.thread,
                node: target.node,
                secret: target.secret,
            },
            draft_key,
            active: true,
            input,
            input_sync,
            text: initial_draft,
            last_connected: connected,
            _subscriptions: subscriptions,
        }
    }

    /// Flushes the textarea's live value into [`Ui`]'s per-thread draft map
    /// and retires this composer so any delayed change notifications are
    /// ignored.
    pub(crate) fn flush_and_deactivate(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }

        let live = self.input.read(cx).value().to_string();

        self.text = live.clone();
        self.ui
            .update(cx, |ui, _| ui.set_draft(self.draft_key.clone(), live));
        self.active = false;
    }

    /// Appends `@[<sender>] ` to the live draft (inserting a leading space when
    /// needed), updates the saved draft, and focuses the composer textarea.
    pub(crate) fn insert_mention(
        &mut self,
        sender: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sender = sender.trim();

        if sender.is_empty() || !self.active {
            return;
        }

        let mut next = self.input.read(cx).value().to_string();

        if !next.is_empty() && !next.chars().last().is_some_and(char::is_whitespace) {
            next.push(' ');
        }

        next.push_str(&format!("@[{sender}] "));
        self.input_sync
            .set_textarea_value(&self.input, next.clone(), window, cx);
        self.text = next.clone();
        self.ui
            .update(cx, |ui, _| ui.set_draft(self.draft_key.clone(), next));
        self.input.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    /// Sends the current draft through [`send_current`] and clears the local
    /// counter mirror and saved draft when the send is accepted.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }

        if send_current(
            &self.ui,
            &self.target,
            &self.input,
            &self.input_sync,
            window,
            cx,
        ) {
            self.text.clear();
            self.ui.update(cx, |ui, _| ui.clear_draft(&self.draft_key));
            cx.notify();
        }
    }

    /// Returns the underlying kit [`TextareaState`] entity for raw input and
    /// IME composition tests.
    #[cfg(test)]
    pub(crate) fn input(&self) -> &Entity<TextareaState> {
        &self.input
    }
}

impl Render for Composer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (connected, device_name) = match connected_device(self.ui.read(cx)) {
            Some(device) => (true, device.name),
            None => (false, String::new()),
        };
        let max = text::max_text_bytes(&self.target.thread, &device_name);
        let body = self.text.trim();
        let used = body.len();
        let level = meter_level(used, max);
        let over = level == MeterLevel::Over;
        let can_send = connected && !body.is_empty() && !over;
        let ratio = (used as f32 / max.max(1) as f32).clamp(0.0, 1.0);
        let placeholder = if connected {
            "Message"
        } else {
            "Not connected"
        };
        let theme = cx.theme();
        let border = theme.border;
        let secondary = theme.secondary;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let warning = theme.warning;
        let danger = theme.danger;
        let mono_font = theme.mono_font_family.clone();
        let meter_color = match level {
            MeterLevel::Normal => primary,
            MeterLevel::Warn => warning,
            MeterLevel::Over => danger,
        };
        let counter_color = match level {
            MeterLevel::Normal => muted,
            MeterLevel::Warn => warning,
            MeterLevel::Over => danger,
        };

        div()
            .id("composer-box")
            .test_support()
            .flex_none()
            .border_t_1()
            .border_color(border)
            .px(views::GUTTER)
            .py(px(10.))
            .child(
                div()
                    .bg(secondary)
                    .border_1()
                    .border_color(border)
                    .rounded(views::RADIUS_CARD)
                    .px(px(10.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("composer")
                                    .test_support()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        Textarea::new(&self.input)
                                            .accessibility_id("composer")
                                            .aria_label(placeholder)
                                            .small()
                                            .disabled(!connected)
                                            .w_full()
                                            .min_h(views::CONTROL_H)
                                            .max_h(px(COMPOSER_MAX_H)),
                                    ),
                            )
                            .child(views::labelled(
                                Button::new("composer-send")
                                    .primary()
                                    .small()
                                    .icon(views::extra_icon(AssetIconName::Send))
                                    .label("Send")
                                    .disabled(!can_send)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send(window, cx);
                                    })),
                                "Send",
                            )),
                    )
                    .child(
                        div()
                            .id("composer-meter")
                            .test_support()
                            .w_full()
                            .h(px(2.))
                            .rounded_full()
                            .bg(border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(ratio))
                                    .rounded_full()
                                    .bg(meter_color),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .text_size(views::TEXT_CAPTION)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_color(muted)
                                    .child(views::kbd_badge("Enter", cx))
                                    .child(views::text("send"))
                                    .child(views::text("·"))
                                    .child(views::kbd_badge("Shift+Enter", cx))
                                    .child(views::text("newline")),
                            )
                            .child(
                                div()
                                    .id("composer-counter")
                                    .test_support()
                                    .flex_none()
                                    .font_family(mono_font)
                                    .text_color(counter_color)
                                    .when(level != MeterLevel::Normal, |d| {
                                        d.font_weight(FontWeight::SEMIBOLD)
                                    })
                                    .child(views::text(format!("{used}/{max}"))),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    mod chat_craft_and_perf {
        use super::super::{MeterLevel, meter_level};

        #[test]
        fn meter_level_thresholds() {
            assert_eq!(meter_level(0, 0), MeterLevel::Normal);
            assert_eq!(meter_level(1, 0), MeterLevel::Over);
            assert_eq!(meter_level(84, 100), MeterLevel::Normal);
            assert_eq!(meter_level(85, 100), MeterLevel::Warn);
            assert_eq!(meter_level(100, 100), MeterLevel::Warn);
            assert_eq!(meter_level(101, 100), MeterLevel::Over);
        }
    }
}
