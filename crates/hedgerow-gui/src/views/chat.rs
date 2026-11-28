//! A conversation: header, message list, and composer.

use std::cell::Cell;
use std::time::Duration;

use chrono::NaiveDate;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, RenderOnce, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div, point,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::model::{DeliveryStatus, Direction, Message, ThreadId};
use hedgerow_core::session::{Command, Guard};
use hedgerow_core::store::Store;

use super::composer::Composer;
use crate::app::{ChatTarget, Ui, View, should_mark_read, window_focused};
use crate::format;
use crate::views::{self, layers::LayerStack};

/// How many of the newest messages a thread shows.
const MESSAGE_LIMIT: u32 = 500;

/// How long a message found by search stays highlighted.
const FLASH: Duration = Duration::from_secs(2);

/// Title and detail line of a thread header.
#[derive(Clone, Debug, PartialEq)]
struct Header {
    /// Channel or contact name.
    title: String,
    /// For contacts: type and route.
    detail: Option<String>,
}

/// Looks up the header of `thread` on `node`.
fn header_for(store: &Store, node: &str, thread: &ThreadId) -> Header {
    match thread {
        ThreadId::Channel(idx) => {
            let name = store
                .channels(node)
                .unwrap_or_default()
                .into_iter()
                .find(|c| c.idx == *idx)
                .map_or_else(|| format!("Channel {idx}"), |c| c.name);

            Header {
                title: name,
                detail: None,
            }
        }
        ThreadId::Contact(prefix) => {
            let contact = store
                .contacts(node)
                .unwrap_or_default()
                .into_iter()
                .find(|c| c.public_key.starts_with(prefix.as_str()));

            match contact {
                Some(c) => Header {
                    detail: Some(format!(
                        "{} · {}",
                        c.kind.label(),
                        format::path_label(c.path_len)
                    )),
                    title: c.name,
                },
                None => Header {
                    title: prefix.clone(),
                    detail: None,
                },
            }
        }
    }
}

/// The newest messages of `thread` on `node`: at least `limit` of them, and
/// when `reveal` names a message, enough to include it. The count doubles
/// until the oldest loaded message is no newer than `reveal` or the thread
/// is exhausted, and `limit` keeps the final count so later reloads still
/// include the message.
fn load_messages(
    store: &Store,
    node: &str,
    thread: &ThreadId,
    reveal: Option<i64>,
    limit: &Cell<u32>,
) -> Vec<Message> {
    loop {
        let wanted = limit.get();
        let messages = store.messages(node, thread, wanted).unwrap_or_else(|e| {
            tracing::warn!("read messages: {e}");
            Vec::new()
        });
        let exhausted = u32::try_from(messages.len()).is_ok_and(|n| n < wanted);
        let reaches = reveal.is_none_or(|id| messages.first().is_some_and(|m| m.id <= id));

        if exhausted || reaches {
            return messages;
        }

        limit.set(wanted.saturating_mul(2));
    }
}

/// Where the message list should scroll after a load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollTarget {
    /// Center the row of message `id`.
    Message(i64),
    /// Scroll to the newest message at the bottom.
    Bottom,
}

/// Chooses whether to center message `reveal` (when it is among the displayed
/// `ids`) or scroll to the bottom of the list.
fn scroll_target(reveal: Option<i64>, ids: &[i64]) -> ScrollTarget {
    match reveal {
        Some(id) if ids.contains(&id) => ScrollTarget::Message(id),
        _ => ScrollTarget::Bottom,
    }
}

/// The messages of `thread`, each with the day separator that precedes it.
fn with_day_labels(messages: &[Message], now: i64) -> Vec<(Message, Option<String>)> {
    let mut previous: Option<NaiveDate> = None;

    messages
        .iter()
        .map(|m| {
            let ts = format::display_ts(m);
            let day = format::local_date(ts);
            let label = (previous != Some(day)).then(|| format::day_label(now, ts));

            previous = Some(day);

            (m.clone(), label)
        })
        .collect()
}

/// Newest incoming message id in `messages`.
fn newest_incoming(messages: &[Message]) -> Option<i64> {
    messages
        .iter()
        .rev()
        .find(|m| m.direction == Direction::In)
        .map(|m| m.id)
}

/// The chat view of one thread on `node`. The shell remounts this entity
/// whenever [`ChatTarget::key`] changes, so the draft and local state belong to
/// one node and one channel.
pub struct Chat {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Thread, node, and channel secret this chat belongs to.
    target: ChatTarget,
    /// Message id captured from [`Ui::reveal`] on mount, if any.
    reveal: Option<i64>,
    /// Current message load limit, expanded when needed to reach `reveal`.
    limit: Cell<u32>,
    /// Newest incoming message id seen so far; a growing id means a new arrival.
    seen: Option<i64>,
    /// Whether the initial scroll after mount is still pending.
    opening: bool,
    /// Newest displayed message id on the last load, to scroll on new messages.
    last_newest: Option<i64>,
    /// Message id currently flashing after opening from search.
    flash: Option<i64>,
    /// Scroll handle for the message list.
    scroll: ScrollHandle,
    /// Composer child view owning the draft textarea.
    composer: Entity<Composer>,
    /// Subscription to [`Ui`].
    _subscription: Subscription,
    /// Timer task that clears `flash` after [`FLASH`].
    _flash_task: Option<Task<()>>,
}

impl Chat {
    /// Creates a fresh chat view for `target`, captures and clears any one-shot
    /// [`Ui::reveal`] target, and starts the flash timer when one is present.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        target: ChatTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Chat {
        let reveal = ui.read(cx).reveal;

        if reveal.is_some() {
            ui.update(cx, |ui, _| {
                ui.reveal = None;
            });
        }

        let limit = Cell::new(MESSAGE_LIMIT);
        let initial_messages = {
            let ui = ui.read(cx);

            ui.node.as_deref().map_or_else(Vec::new, |node| {
                load_messages(&ui.store, node, &target.thread, reveal, &limit)
            })
        };
        let seen = newest_incoming(&initial_messages);
        let flash = reveal;
        let flash_task = reveal.map(|_| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FLASH).await;

                let _ = this.update(cx, |this, cx| {
                    this.flash = None;
                    cx.notify();
                });
            })
        });
        let composer = cx.new(|cx| Composer::new(ui.clone(), layers, target.clone(), window, cx));
        let subscription = cx.observe(&ui, |_, _, cx| cx.notify());

        Chat {
            ui,
            target,
            reveal,
            limit,
            seen,
            opening: true,
            last_newest: None,
            flash,
            scroll: ScrollHandle::new(),
            composer,
            _subscription: subscription,
            _flash_task: flash_task,
        }
    }

    /// Returns the composer's [`gpui_kit::component::input::TextareaState`] for
    /// headless UI tests.
    #[cfg(test)]
    pub(crate) fn composer_input(
        &self,
        cx: &App,
    ) -> Entity<gpui_kit::component::input::TextareaState> {
        self.composer.read(cx).input().clone()
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (header, messages, now) = {
            let ui = self.ui.read(cx);
            let header = ui.node.as_deref().map_or_else(
                || Header {
                    title: String::new(),
                    detail: None,
                },
                |node| header_for(&ui.store, node, &self.target.thread),
            );
            let messages = ui.node.as_deref().map_or_else(Vec::new, |node| {
                load_messages(
                    &ui.store,
                    node,
                    &self.target.thread,
                    self.reveal,
                    &self.limit,
                )
            });

            (header, messages, ui.now)
        };
        let newest = messages.last().map(|m| m.id);
        let latest_in = newest_incoming(&messages);

        if latest_in != self.seen {
            let previous = self.seen;

            self.seen = latest_in;

            if should_mark_read(previous, latest_in, window_focused()) {
                let ui = self.ui.clone();
                let thread = self.target.thread.clone();
                let expected_node = self.target.node.clone();

                window.on_next_frame(move |_, cx| {
                    ui.update(cx, |ui, cx| {
                        if ui.view == View::Thread(thread.clone()) && ui.node == expected_node {
                            ui.mark_read(&thread, cx);
                        }
                    });
                });
            }
        }

        let is_channel = matches!(self.target.thread, ThreadId::Channel(_));
        let flashing = self.flash;
        let items = with_day_labels(&messages, now);
        let ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let secondary = theme.secondary;

        let mut rows: Vec<AnyElement> = Vec::new();
        let mut revealed_row_ix: Option<usize> = None;

        for (message, day) in items {
            if let Some(day) = day {
                rows.push(
                    div()
                        .self_center()
                        .mt(px(10.))
                        .mb(px(4.))
                        .px(px(10.))
                        .py(px(1.))
                        .rounded(px(10.))
                        .text_size(views::TEXT_CAPTION)
                        .text_color(muted)
                        .bg(secondary)
                        .child(views::text(day))
                        .into_any_element(),
                );
            }

            let row_ix = rows.len();

            if self.reveal == Some(message.id) {
                revealed_row_ix = Some(row_ix);
            }

            rows.push(
                Bubble {
                    ui: self.ui.clone(),
                    flash: flashing == Some(message.id),
                    message,
                    is_channel,
                    node: self.target.node.clone(),
                }
                .into_any_element(),
            );
        }

        if self.opening {
            self.opening = false;
            self.last_newest = newest;

            match scroll_target(self.reveal, &ids) {
                ScrollTarget::Message(_) => {
                    if let Some(row_ix) = revealed_row_ix {
                        let scroll = self.scroll.clone();
                        let weak = cx.entity().downgrade();

                        window.on_next_frame(move |window, _| {
                            if weak.upgrade().is_none() {
                                return;
                            }

                            if let Some(row_bounds) = scroll.bounds_for_item(row_ix) {
                                let viewport = scroll.bounds();
                                let max_y = scroll.max_offset().y;
                                let y = (viewport.center().y - row_bounds.center().y)
                                    .clamp(-max_y, px(0.));

                                scroll.set_offset(point(scroll.offset().x, y));
                            } else {
                                scroll.scroll_to_bottom();
                            }

                            window.refresh();
                        });
                    } else {
                        self.scroll.scroll_to_bottom();
                    }
                }
                ScrollTarget::Bottom => {
                    self.scroll.scroll_to_bottom();
                }
            }
        } else if newest != self.last_newest {
            self.last_newest = newest;
            self.scroll.scroll_to_bottom();
        }

        let empty = rows.is_empty();
        let Header { title, detail } = header;
        let ui_unread = self.ui.clone();
        let unread_thread = self.target.thread.clone();

        div()
            .id("chat")
            .test_support()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("pane-head")
                    .test_support()
                    .flex_none()
                    .h(views::BAR_H)
                    .px(views::GUTTER)
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("pane-title")
                                    .test_support()
                                    .text_size(views::TEXT_TITLE)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(views::text(title)),
                            )
                            .when_some(detail, |d, detail| {
                                d.child(
                                    div()
                                        .text_size(views::TEXT_CAPTION)
                                        .text_color(muted)
                                        .truncate()
                                        .child(views::text(detail)),
                                )
                            }),
                    )
                    .child(views::labelled(
                        Button::new("mark-unread")
                            .secondary()
                            .small()
                            .label("Mark as unread")
                            .on_click(move |_, _, cx| {
                                ui_unread.update(cx, |ui, cx| ui.mark_unread(&unread_thread, cx));
                            }),
                        "Mark as unread",
                    )),
            )
            .child(
                div()
                    .id("msgs")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(views::GUTTER)
                    .py(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(empty, |d| {
                        d.child(
                            div()
                                .id("msgs-empty")
                                .test_support()
                                .m_auto()
                                .p(px(24.))
                                .text_color(muted)
                                .child(views::text("No messages yet")),
                        )
                    })
                    .children(rows)
                    .vertical_scrollbar(&self.scroll),
            )
            .child(self.composer.clone())
    }
}

/// One message bubble, rendered as a direct row of the message list.
#[derive(IntoElement)]
struct Bubble {
    /// Shared application state for retrying failed sends.
    ui: Entity<Ui>,
    /// Message row to display.
    message: Message,
    /// Whether this bubble belongs to a channel thread.
    is_channel: bool,
    /// Node id captured when the chat mounted, used as the Retry guard.
    node: Option<String>,
    /// Whether this bubble is currently highlighted from a search jump.
    flash: bool,
}

impl RenderOnce for Bubble {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Bubble {
            ui,
            message,
            is_channel,
            node,
            flash,
        } = self;
        let outgoing = message.direction == Direction::Out;
        let sender = (is_channel && !outgoing)
            .then(|| message.sender.clone())
            .flatten();
        let clock = format::clock(format::display_ts(&message));
        let glyph = format::status_glyph(message.status);
        let failed = message.status == DeliveryStatus::Failed;
        let id = message.id;
        let row_id = u64::try_from(id).unwrap_or(0);
        let hover = format::hover_title(&message);
        let theme = cx.theme();
        let dark = theme.is_dark();
        let secondary = theme.secondary;
        let primary = theme.primary;
        let primary_fg = theme.primary_foreground;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let named = sender
            .as_deref()
            .map(|name| format::name_colors(name, dark, secondary));
        let (bubble_bg, bubble_fg) = if outgoing {
            (primary, primary_fg)
        } else if let Some(colors) = named {
            (colors.tint, fg)
        } else {
            (secondary, fg)
        };
        let bubble = div()
            .id(("bubble", row_id))
            .test_support()
            .px(px(12.))
            .py(px(8.))
            .rounded(views::RADIUS_CARD)
            .bg(bubble_bg)
            .text_color(bubble_fg)
            .aria_description(hover.clone())
            .tooltip(move |window, cx| {
                let tip = hover.clone();

                Tooltip::element(move |_, _| views::text(tip.clone())).build(window, cx)
            })
            .child(views::text(message.text));

        div()
            .id(("msg", row_id))
            .test_support()
            .relative()
            .flex()
            .flex_col()
            .max_w(relative(0.7))
            .when(outgoing, |d| d.self_end().items_end())
            .when(!outgoing, |d| {
                d.self_start().items_start().child(
                    div()
                        .id(("incoming", row_id))
                        .test_support()
                        .absolute()
                        .size_0(),
                )
            })
            .when(named.is_some(), |d| {
                d.child(
                    div()
                        .id(("named-bubble", row_id))
                        .test_support()
                        .absolute()
                        .size_0(),
                )
            })
            .when(flash, |d| {
                d.child(
                    div()
                        .id(("flash", row_id))
                        .test_support()
                        .absolute()
                        .size_0(),
                )
            })
            .when_some(sender.zip(named), |d, (sender, colors)| {
                d.child(
                    div()
                        .px(px(4.))
                        .pb(px(2.))
                        .text_size(views::TEXT_CAPTION)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.name)
                        .child(views::text(sender)),
                )
            })
            .child(
                div()
                    .when(flash, |d| {
                        d.p(px(2.))
                            .rounded(views::RADIUS_CARD + px(2.))
                            .border_2()
                            .border_color(primary)
                    })
                    .child(bubble),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(4.))
                    .pt(px(2.))
                    .text_size(views::TEXT_EYEBROW)
                    .text_color(muted)
                    .child(views::text(clock))
                    .when(outgoing && !glyph.is_empty(), |d| {
                        d.child(
                            div()
                                .when(failed, |d| {
                                    d.text_color(danger).font_weight(FontWeight::BOLD)
                                })
                                .child(views::text(glyph)),
                        )
                    })
                    .when(failed, |d| {
                        d.child(views::labelled(
                            Button::new(("retry", row_id))
                                .secondary()
                                .xsmall()
                                .label("Retry")
                                .on_click(move |_, _, cx| {
                                    if let Some(node) = &node {
                                        ui.read(cx).send_guarded(
                                            node,
                                            Guard::Node,
                                            Command::Retry { message_id: id },
                                        );
                                    }
                                }),
                            "Retry",
                        ))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod scroll_target {
        use super::*;

        #[test]
        fn should_aim_at_the_revealed_message_and_fall_back_to_the_bottom() {
            assert_eq!(
                scroll_target(Some(42), &[10, 42, 99]),
                ScrollTarget::Message(42)
            );
            assert_eq!(scroll_target(Some(42), &[10, 99]), ScrollTarget::Bottom);
        }

        #[test]
        fn should_only_scroll_to_the_bottom_without_a_reveal() {
            assert_eq!(scroll_target(None, &[10, 42, 99]), ScrollTarget::Bottom);
            assert_eq!(scroll_target(None, &[]), ScrollTarget::Bottom);
        }
    }
}
