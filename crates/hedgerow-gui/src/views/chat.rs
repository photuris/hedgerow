//! A conversation: header, virtualized message list, context menu, and composer.

use std::cell::Cell;
use std::collections::HashMap;
#[cfg(test)]
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, MouseButton,
    ParentElement as _, Pixels, Render, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Sizable as _, Theme as KitTheme,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div, list,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::model::{
    Channel, DeliveryStatus, Direction, Message, MessagePage, NotifyMode, StoreRevisionsSnapshot,
    ThreadId,
};
use hedgerow_core::session::{Command, Guard};
use hedgerow_core::store::Store;
use hedgerow_core::text;

use super::composer::Composer;
use crate::app::{
    ChatCacheEntry, ChatCacheHeader, ChatTarget, Ui, View, should_mark_read, window_focused,
};
use crate::format::{self, BubbleColors};
use crate::views::{
    self,
    layers::{LayerStack, PRIORITY_MSG_MENU},
};

/// How many of the newest messages a thread initially shows, and how many more
/// each `"Load older messages"` click adds.
const MESSAGE_LIMIT: u32 = 500;

/// How long a message found by search stays highlighted.
const FLASH: Duration = Duration::from_secs(2);

/// Extra vertical overdraw measured above and below the message viewport.
const LIST_OVERDRAW: Pixels = px(400.);

/// `Public`, `Hashtag` (secret derived from `#name`), or `Private`.
fn channel_kind(ch: &Channel) -> &'static str {
    if ch.secret == text::PUBLIC_CHANNEL_SECRET {
        "Public"
    } else if text::hashtag_secret(&ch.name).is_ok_and(|secret| secret == ch.secret) {
        "Hashtag"
    } else {
        "Private"
    }
}

/// Domain revision governing a thread's header metadata: `channels` for
/// channel threads and `contacts` for direct threads.
fn header_rev(revs: &StoreRevisionsSnapshot, thread: &ThreadId) -> u64 {
    match thread {
        ThreadId::Channel(_) => revs.channels,
        ThreadId::Contact(_) => revs.contacts,
    }
}

/// Looks up the header of `thread` on `node` via single-row indexed queries.
fn header_for(store: &Store, node: &str, thread: &ThreadId) -> ChatCacheHeader {
    match thread {
        ThreadId::Channel(idx) => {
            let channel = store.channel(node, *idx).unwrap_or_else(|e| {
                tracing::warn!("read channel {idx}: {e}");
                None
            });

            match channel {
                Some(c) => {
                    let kind = channel_kind(&c);

                    ChatCacheHeader {
                        title: c.name,
                        detail: Some(format!("{kind} · Slot {idx}")),
                        channel_slot: Some(*idx),
                        channel_kind: Some(kind),
                    }
                }
                None => ChatCacheHeader {
                    title: format!("Channel {idx}"),
                    detail: None,
                    channel_slot: Some(*idx),
                    channel_kind: None,
                },
            }
        }
        ThreadId::Contact(prefix) => {
            let contact = store.contact_by_prefix(node, prefix).unwrap_or_else(|e| {
                tracing::warn!("read contact {prefix}: {e}");
                None
            });

            match contact {
                Some(c) => ChatCacheHeader {
                    title: c.name,
                    detail: Some(format!(
                        "{} · {}",
                        c.kind.label(),
                        format::path_label(c.path_len)
                    )),
                    channel_slot: None,
                    channel_kind: None,
                },
                None => ChatCacheHeader {
                    title: prefix.clone(),
                    detail: None,
                    channel_slot: None,
                    channel_kind: None,
                },
            }
        }
    }
}

/// Loads the newest page of `thread` on `node` in a single SQLite read
/// transaction. When `reveal` names a message, `limit` doubles until the
/// oldest loaded message is no newer than `reveal` or no older rows remain,
/// keeping the expanded `limit` so later reloads still include the message.
fn load_page(
    store: &Store,
    node: &str,
    thread: &ThreadId,
    reveal: Option<i64>,
    limit: &Cell<u32>,
) -> MessagePage {
    loop {
        let wanted = limit.get();
        let page = store
            .messages_page(node, thread, wanted)
            .unwrap_or_else(|e| {
                tracing::warn!("read messages: {e}");
                MessagePage {
                    messages: Vec::new(),
                    has_older: false,
                }
            });
        let reaches = reveal.is_none_or(|id| page.messages.first().is_some_and(|m| m.id <= id));

        if !page.has_older || reaches {
            return page;
        }

        let next = wanted.saturating_mul(2);

        if next == wanted {
            return page;
        }

        limit.set(next);
    }
}

/// Whether `curr` visually clusters directly under `prev`.
///
/// Messages cluster when they fall on the same local calendar day, share the
/// same direction and sender, and `curr`'s display timestamp is non-decreasing
/// and at most 300 seconds after `prev`.
pub(crate) fn clusters_with(
    prev: &Message,
    curr: &Message,
    prev_day: NaiveDate,
    curr_day: NaiveDate,
) -> bool {
    if prev_day != curr_day || prev.direction != curr.direction || prev.sender != curr.sender {
        return false;
    }

    let prev_ts = format::display_ts(prev);
    let curr_ts = format::display_ts(curr);

    curr_ts >= prev_ts && curr_ts.saturating_sub(prev_ts) <= 300
}

/// Theme colour signature governing pre-computed bubble styles.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ThemeSig {
    secondary: Hsla,
    background: Hsla,
    foreground: Hsla,
    palette: [Hsla; 6],
}

impl ThemeSig {
    fn from_theme(theme: &KitTheme) -> Self {
        Self {
            secondary: theme.secondary,
            background: theme.background,
            foreground: theme.foreground,
            palette: views::semantic_palette(theme),
        }
    }
}

/// Stable identity key for a virtualized row in [`Chat`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatRowKey {
    /// Top `"Load older messages"` pagination button.
    LoadOlder,
    /// Calendar-day separator preceding `first_msg_id`.
    Day { first_msg_id: i64 },
    /// Message bubble for row `id`.
    Message(i64),
}

/// Pre-computed display fields for a single message bubble.
#[derive(Clone, Debug, PartialEq)]
struct CachedBubble {
    /// Stored message data.
    message: Message,
    /// Pre-formatted local `HH:MM` timestamp.
    clock: SharedString,
    /// Theme-harmonized sender label, bubble tint, and hairline border for
    /// named incoming channel messages.
    sender_colors: Option<BubbleColors>,
    /// Whether this bubble begins a visual message cluster.
    cluster_start: bool,
    /// Whether this bubble ends its visual message cluster.
    cluster_end: bool,
}

/// One virtualized item in the chat message list.
#[derive(Clone, Debug, PartialEq)]
enum ChatRow {
    /// Top `"Load older messages"` button row.
    LoadOlder,
    /// Calendar-day separator pill preceding `first_msg_id`.
    Day {
        first_msg_id: i64,
        label: SharedString,
    },
    /// One message bubble row.
    Bubble(CachedBubble),
}

impl ChatRow {
    /// Stable identity key for diffing and scroll-anchor restoration.
    fn key(&self) -> ChatRowKey {
        match self {
            ChatRow::LoadOlder => ChatRowKey::LoadOlder,
            ChatRow::Day { first_msg_id, .. } => ChatRowKey::Day {
                first_msg_id: *first_msg_id,
            },
            ChatRow::Bubble(b) => ChatRowKey::Message(b.message.id),
        }
    }
}

/// Cache key for [`Chat::rows`] scoped to split message/channel revisions.
#[derive(Clone, Debug, PartialEq)]
struct RowsCacheKey {
    node: Option<String>,
    message_inserts_rev: u64,
    message_statuses_rev: u64,
    channels_rev: u64,
    limit: u32,
    local_day: NaiveDate,
    theme: ThemeSig,
}

/// Computes contrast-verified bubble colours for a channel sender from the
/// theme's 6-hue semantic palette.
fn sender_colors_for(name: &str, theme: &ThemeSig) -> BubbleColors {
    format::sender_bubble_colors(
        name,
        &theme.palette,
        theme.background,
        theme.secondary,
        theme.foreground,
    )
}

/// Builds the flat virtualized row list for `messages`, pre-computing local
/// timestamps, day separators, clustering flags, and theme-harmonized per-sender
/// bubble colours once.
fn build_rows(
    messages: &[Message],
    has_older: bool,
    is_channel: bool,
    now: i64,
    theme: &ThemeSig,
) -> Vec<ChatRow> {
    let mut rows = Vec::with_capacity(messages.len() + 8);

    if has_older {
        rows.push(ChatRow::LoadOlder);
    }

    let days: Vec<(i64, NaiveDate)> = messages
        .iter()
        .map(|m| {
            let ts = format::display_ts(m);

            (ts, format::local_date(ts))
        })
        .collect();
    let mut previous_day: Option<NaiveDate> = None;
    let mut name_palette: HashMap<String, BubbleColors> = HashMap::new();

    for (i, message) in messages.iter().enumerate() {
        let (ts, day) = days[i];

        if previous_day != Some(day) {
            rows.push(ChatRow::Day {
                first_msg_id: message.id,
                label: SharedString::from(format::day_label(now, ts)),
            });
            previous_day = Some(day);
        }

        let cluster_start = i == 0 || !clusters_with(&messages[i - 1], message, days[i - 1].1, day);
        let cluster_end = i + 1 == messages.len()
            || !clusters_with(message, &messages[i + 1], day, days[i + 1].1);
        let clock = SharedString::from(format::clock(ts));
        let outgoing = message.direction == Direction::Out;
        let sender_colors = (is_channel && !outgoing)
            .then_some(message.sender.as_deref())
            .flatten()
            .map(|name| {
                *name_palette
                    .entry(name.to_string())
                    .or_insert_with(|| sender_colors_for(name, theme))
            });

        rows.push(ChatRow::Bubble(CachedBubble {
            message: message.clone(),
            clock,
            sender_colors,
            cluster_start,
            cluster_end,
        }));
    }

    rows
}

/// Computes `(common_prefix, common_suffix)` by [`ChatRowKey`] with
/// `prefix + suffix <= min(old_rows.len(), new_rows.len())`.
fn row_key_diff(old_rows: &[ChatRow], new_rows: &[ChatRow]) -> (usize, usize) {
    let min_len = old_rows.len().min(new_rows.len());
    let mut prefix = 0;

    while prefix < min_len && old_rows[prefix].key() == new_rows[prefix].key() {
        prefix += 1;
    }

    let max_suffix = min_len - prefix;
    let mut suffix = 0;

    while suffix < max_suffix
        && old_rows[old_rows.len() - 1 - suffix].key()
            == new_rows[new_rows.len() - 1 - suffix].key()
    {
        suffix += 1;
    }

    (prefix, suffix)
}

/// Resolves a previously captured visual anchor `(key, offset)` into `new_rows`.
///
/// - When `key` is `ChatRowKey::Day { first_msg_id }` and pagination merged
///   that day pill away, falls back to `ChatRowKey::Message(first_msg_id)` at
///   offset `0`.
/// - When `key` is `ChatRowKey::LoadOlder` and older messages were prepended
///   (so the oldest message id changed), anchors on the previous oldest
///   message at offset `0` so the viewport stays on the rows the user was
///   reading below the button.
fn resolve_anchor(
    anchor: (ChatRowKey, Pixels),
    old_first_msg_id: Option<i64>,
    new_rows: &[ChatRow],
) -> Option<ListOffset> {
    let (key, offset) = anchor;

    match key {
        ChatRowKey::LoadOlder => {
            let new_first_msg_id = first_message_id(new_rows);

            if new_first_msg_id != old_first_msg_id
                && let Some(id) = old_first_msg_id
                && let Some(item_ix) = new_rows
                    .iter()
                    .position(|r| r.key() == ChatRowKey::Message(id))
            {
                return Some(ListOffset {
                    item_ix,
                    offset_in_item: px(0.),
                });
            }

            new_rows
                .iter()
                .position(|r| r.key() == ChatRowKey::LoadOlder)
                .map(|item_ix| ListOffset {
                    item_ix,
                    offset_in_item: offset,
                })
        }
        ChatRowKey::Day { first_msg_id } => {
            if let Some(item_ix) = new_rows.iter().position(|r| r.key() == key) {
                Some(ListOffset {
                    item_ix,
                    offset_in_item: offset,
                })
            } else {
                new_rows
                    .iter()
                    .position(|r| r.key() == ChatRowKey::Message(first_msg_id))
                    .map(|item_ix| ListOffset {
                        item_ix,
                        offset_in_item: px(0.),
                    })
            }
        }
        ChatRowKey::Message(_) => {
            new_rows
                .iter()
                .position(|r| r.key() == key)
                .map(|item_ix| ListOffset {
                    item_ix,
                    offset_in_item: offset,
                })
        }
    }
}

/// First (oldest) message id in `rows`.
fn first_message_id(rows: &[ChatRow]) -> Option<i64> {
    rows.iter().find_map(|r| match r {
        ChatRow::Bubble(b) => Some(b.message.id),
        _ => None,
    })
}

/// Last (newest) message id in `rows`.
fn newest_message_id(rows: &[ChatRow]) -> Option<i64> {
    rows.iter().rev().find_map(|r| match r {
        ChatRow::Bubble(b) => Some(b.message.id),
        _ => None,
    })
}

/// Newest incoming message id in `messages`.
fn newest_incoming(messages: &[Message]) -> Option<i64> {
    messages
        .iter()
        .rev()
        .find(|m| m.direction == Direction::In)
        .map(|m| m.id)
}

/// Whether the message list is scrolled up away from the newest row.
///
/// Safe on partially measured lists (unlike [`ListState::is_scrolled_to_end`],
/// which returns `None` whenever any off-screen item has unknown height).
fn is_scrolled_up(list_state: &ListState, row_count: usize) -> bool {
    if row_count == 0 {
        return false;
    }

    let viewport = list_state.viewport_bounds();

    if viewport.size.height <= px(0.) {
        return false;
    }

    let last_ix = row_count - 1;

    match list_state.bounds_for_item(last_ix) {
        Some(bounds) => bounds.bottom() > viewport.bottom() + px(4.),
        None => list_state.logical_scroll_top().item_ix < row_count,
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

/// Descriptive tooltip text for an outgoing message delivery status glyph.
fn status_tooltip(status: DeliveryStatus) -> Option<&'static str> {
    match status {
        DeliveryStatus::Pending => Some("Sending…"),
        DeliveryStatus::Sent => Some("Sent"),
        DeliveryStatus::Delivered => Some("Delivered"),
        DeliveryStatus::Failed => Some("Failed to send"),
        DeliveryStatus::Received => None,
    }
}

/// State of an open right-click context menu on a message bubble.
#[derive(Clone, Debug)]
struct MsgMenu {
    /// Stored row id of the clicked message.
    message_id: i64,
    /// Full message text for `"Copy message"`.
    text: String,
    /// Non-empty trimmed sender name for `"Mention @<sender>"` (incoming
    /// channel messages only).
    mention_sender: Option<String>,
    /// Whether `"Retry"` should be shown (outgoing failed messages only).
    can_retry: bool,
    /// Viewport coordinates where the user right-clicked.
    at: (f64, f64),
}

/// The chat view of one thread on `node`. The shell remounts this entity
/// whenever [`ChatTarget::key`] changes, so the draft and local state belong to
/// one node and one channel.
pub struct Chat {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Focus handle of the shell root, restored when the message menu closes.
    shell_focus: FocusHandle,
    /// Thread, node, and channel secret this chat belongs to.
    target: ChatTarget,
    /// Message id captured from [`Ui::reveal`] on mount, if any.
    reveal: Option<i64>,
    /// Current message load limit, expanded when needed to reach `reveal` or
    /// when the user clicks `"Load older messages"`.
    limit: Cell<u32>,
    /// Newest incoming message id seen so far; a growing id means a new arrival.
    seen: Option<i64>,
    /// Whether the initial scroll after mount is still pending.
    opening: bool,
    /// Newest displayed message id on the last load, to detect new arrivals.
    last_newest: Option<i64>,
    /// Number of new incoming messages that arrived while scrolled up.
    unseen_below: usize,
    /// Message id currently flashing after opening from search.
    flash: Option<i64>,
    /// Virtualized list state for the message rows.
    list_state: ListState,
    /// Whether the list was scrolled up on the last render or scroll check.
    last_scrolled_up: bool,
    /// Whether a deferred scroll-state check is already queued for this frame.
    scroll_check_pending: bool,
    /// Cached header keyed by `(node, header_rev)` where `header_rev` is
    /// `channels` for channels and `contacts` for direct threads.
    header_cache: Option<((Option<String>, u64), ChatCacheHeader)>,
    /// Cached fallback notification mode keyed by `(node, threads_rev)` for
    /// threads not yet present in `Ui::cached_threads`.
    notify_cache: Option<((Option<String>, u64), NotifyMode)>,
    /// Memoized local calendar day for the last seen `Ui::now`.
    local_day_cache: Option<(i64, NaiveDate)>,
    /// Cache key that populated `rows`.
    rows_cache_key: Option<RowsCacheKey>,
    /// Loaded messages backing `rows`, in chronological order.
    messages: Vec<Message>,
    /// Whether older messages exist before `messages`.
    has_older: bool,
    /// `(message_inserts, message_statuses, channels)` revisions that
    /// populated `messages`.
    messages_revs: (u64, u64, u64),
    /// Pre-computed virtualized rows for the message list.
    rows: Vec<ChatRow>,
    /// Currently open message context menu, if any.
    menu: Option<MsgMenu>,
    /// Focus handle for the open message context menu.
    menu_focus: Option<FocusHandle>,
    /// Composer child view owning the draft textarea.
    composer: Entity<Composer>,
    /// Subscription to [`Ui`].
    _subscription: Subscription,
    /// Timer task that clears `flash` after [`FLASH`].
    _flash_task: Option<Task<()>>,
    /// Counter incremented when a queued reveal-center callback is dropped
    /// because the chat unmounted, switched thread/channel, or row moved.
    #[cfg(test)]
    reveal_center_dropped: Rc<Cell<u64>>,
    /// Number of SQLite header lookups executed by this chat instance.
    #[cfg(test)]
    header_reloads: Cell<u64>,
    /// Number of full `messages_page` SQLite queries executed by this chat instance.
    #[cfg(test)]
    full_page_reloads: Cell<u64>,
    /// Number of incremental `messages_since` SQLite queries executed by this chat instance.
    #[cfg(test)]
    incremental_queries: Cell<u64>,
    /// Exact row count passed to `list_state.splice` by the last incremental append.
    #[cfg(test)]
    last_incremental_splice: Cell<Option<usize>>,
    /// Counter incremented when a deferred scroll-check callback drops because
    /// the chat unmounted before delivery.
    #[cfg(test)]
    scroll_check_dropped: Rc<Cell<u64>>,
    /// Counter incremented when a deferred scroll-check callback runs on a
    /// live chat entity.
    #[cfg(test)]
    scroll_check_ran: Rc<Cell<u64>>,
}

impl Chat {
    /// Creates a fresh chat view for `target`, captures and clears any one-shot
    /// [`Ui::reveal`] target, reuses any fresh [`Ui::chat_cache`] entry when
    /// `reveal` is `None`, and starts the flash timer when one is present.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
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
        let list_state = ListState::new(0, ListAlignment::Bottom, LIST_OVERDRAW);

        #[cfg(test)]
        let scroll_check_dropped = Rc::new(Cell::new(0));
        #[cfg(test)]
        let scroll_check_ran = Rc::new(Cell::new(0));

        // Never borrow `list_state` inside its scroll handler: GPUI holds
        // `list_state.0.borrow_mut()` across the callback during wheel events.
        list_state.set_scroll_handler(cx.listener(|this, _evt, window, cx| {
            if this.scroll_check_pending {
                return;
            }

            this.scroll_check_pending = true;
            let weak = cx.entity().downgrade();
            #[cfg(test)]
            let dropped = Rc::clone(&this.scroll_check_dropped);

            window.defer(cx, move |_window, cx| {
                let Some(chat) = weak.upgrade() else {
                    #[cfg(test)]
                    dropped.set(dropped.get() + 1);
                    return;
                };

                chat.update(cx, |this, cx| {
                    this.scroll_check_pending = false;
                    #[cfg(test)]
                    this.scroll_check_ran.set(this.scroll_check_ran.get() + 1);

                    let now_up = is_scrolled_up(&this.list_state, this.rows.len());

                    if now_up != this.last_scrolled_up || (!now_up && this.unseen_below > 0) {
                        this.last_scrolled_up = now_up;
                        cx.notify();
                    }
                });
            });
        }));

        let target_key = target.key();
        #[cfg(test)]
        let mut initial_page_reloads = 0u64;
        let (initial_messages, has_older, header_cache, node, revs, now) = {
            let ui_ref = ui.read(cx);
            let node = ui_ref.node.clone();
            let revs = ui_ref.store_revisions();
            let now = ui_ref.now;
            let h_rev = header_rev(&revs, &target.thread);
            let cached = if reveal.is_none() && node.is_some() {
                ui_ref.cached_chat(&target_key)
            } else {
                None
            };
            let header_cache = cached.as_ref().and_then(|entry| {
                entry
                    .header
                    .as_ref()
                    .filter(|(_, rev)| *rev == h_rev)
                    .map(|(hdr, rev)| ((node.clone(), *rev), hdr.clone()))
            });
            let (messages, has_older) = match cached.as_ref().filter(|entry| {
                entry.message_inserts_rev == revs.message_inserts
                    && entry.message_statuses_rev == revs.message_statuses
                    && entry.channels_rev == revs.channels
                    && entry.limit == limit.get()
            }) {
                Some(entry) => ((*entry.messages).clone(), entry.has_older),
                None => match node.as_deref() {
                    Some(node_id) => {
                        #[cfg(test)]
                        {
                            initial_page_reloads += 1;
                        }

                        let page =
                            load_page(&ui_ref.store, node_id, &target.thread, reveal, &limit);

                        (page.messages, page.has_older)
                    }
                    None => (Vec::new(), false),
                },
            };

            (messages, has_older, header_cache, node, revs, now)
        };

        if node.is_some() && node == target.node {
            let header_entry = header_cache
                .as_ref()
                .map(|((_, rev), hdr)| (hdr.clone(), *rev));

            ui.read(cx).put_chat(
                target_key,
                ChatCacheEntry {
                    messages: Arc::new(initial_messages.clone()),
                    has_older,
                    message_inserts_rev: revs.message_inserts,
                    message_statuses_rev: revs.message_statuses,
                    channels_rev: revs.channels,
                    limit: limit.get(),
                    header: header_entry,
                },
            );
        }

        let seen = newest_incoming(&initial_messages);
        let last_newest = initial_messages.last().map(|m| m.id);
        let local_day = format::local_date(now);
        let theme_sig = ThemeSig::from_theme(cx.theme());
        let is_channel = matches!(target.thread, ThreadId::Channel(_));
        let rows = build_rows(&initial_messages, has_older, is_channel, now, &theme_sig);
        let rows_cache_key = Some(RowsCacheKey {
            node,
            message_inserts_rev: revs.message_inserts,
            message_statuses_rev: revs.message_statuses,
            channels_rev: revs.channels,
            limit: limit.get(),
            local_day,
            theme: theme_sig,
        });
        let messages_revs = (revs.message_inserts, revs.message_statuses, revs.channels);

        list_state.reset(rows.len());

        let flash = reveal;
        let flash_task = reveal.map(|flashed_id| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FLASH).await;

                let _ = this.update(cx, |this, cx| {
                    this.flash = None;

                    if let Some(ix) = this
                        .rows
                        .iter()
                        .position(|r| r.key() == ChatRowKey::Message(flashed_id))
                    {
                        this.list_state.remeasure_items(ix..ix + 1);
                    }

                    cx.notify();
                });
            })
        });
        let composer =
            cx.new(|cx| Composer::new(ui.clone(), layers.clone(), target.clone(), window, cx));
        let subscription = cx.observe(&ui, |_, _, cx| cx.notify());

        Chat {
            ui,
            layers,
            shell_focus,
            target,
            reveal,
            limit,
            seen,
            opening: true,
            last_newest,
            unseen_below: 0,
            flash,
            list_state,
            last_scrolled_up: false,
            scroll_check_pending: false,
            header_cache,
            notify_cache: None,
            local_day_cache: Some((now, local_day)),
            rows_cache_key,
            messages: initial_messages,
            has_older,
            messages_revs,
            rows,
            menu: None,
            menu_focus: None,
            composer,
            _subscription: subscription,
            _flash_task: flash_task,
            #[cfg(test)]
            reveal_center_dropped: Rc::new(Cell::new(0)),
            #[cfg(test)]
            header_reloads: Cell::new(0),
            #[cfg(test)]
            full_page_reloads: Cell::new(initial_page_reloads),
            #[cfg(test)]
            incremental_queries: Cell::new(0),
            #[cfg(test)]
            last_incremental_splice: Cell::new(None),
            #[cfg(test)]
            scroll_check_dropped,
            #[cfg(test)]
            scroll_check_ran,
        }
    }

    /// Writes the current messages, revisions, and cached header into
    /// [`Ui::chat_cache`] so thread switch-back reuses fresh state with zero
    /// SQLite queries.
    fn write_chat_cache(&self, cx: &App) {
        let ui = self.ui.read(cx);

        if ui.node.is_none() || ui.node != self.target.node {
            return;
        }

        let (message_inserts_rev, message_statuses_rev, channels_rev) = self.messages_revs;
        let header = self
            .header_cache
            .as_ref()
            .and_then(|((cached_node, rev), hdr)| {
                (cached_node == &ui.node).then(|| (hdr.clone(), *rev))
            });

        ui.put_chat(
            self.target.key(),
            ChatCacheEntry {
                messages: Arc::new(self.messages.clone()),
                has_older: self.has_older,
                message_inserts_rev,
                message_statuses_rev,
                channels_rev,
                limit: self.limit.get(),
                header,
            },
        );
    }

    /// Flushes the composer's live textarea text into [`Ui`]'s per-thread draft
    /// map and retires the composer before this chat unmounts.
    pub(crate) fn flush_draft(&self, cx: &mut App) {
        self.composer
            .update(cx, |composer, cx| composer.flush_and_deactivate(cx));
    }

    /// Removes any open message context menu from [`LayerStack`].
    pub(crate) fn clear_layers(&mut self) {
        self.menu = None;

        if let Some(handle) = self.menu_focus.take() {
            self.layers.remove(&handle);
        }
    }

    /// Opens the message context menu and moves focus to it.
    fn open_menu(&mut self, menu: MsgMenu, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.menu_focus.take() {
            self.layers.remove(&old);
        }

        let handle = cx.focus_handle();

        self.layers.push(PRIORITY_MSG_MENU, handle.clone());
        window.focus(&handle, cx);
        self.menu = Some(menu);
        self.menu_focus = Some(handle);
        cx.notify();
    }

    /// Closes the message context menu and restores focus via the layer stack.
    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;

        if let Some(old) = self.menu_focus.take() {
            self.layers.remove(&old);
        }

        self.layers.apply_net(&self.shell_focus, window, cx);
        cx.notify();
    }

    /// Increases the message load limit by [`MESSAGE_LIMIT`], reloads, splices
    /// the prepended rows, and preserves the user's scroll anchor.
    fn load_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.limit
            .set(self.limit.get().saturating_add(MESSAGE_LIMIT));
        self.rows_cache_key = None;
        self.sync_rows(window, cx);
        cx.notify();
    }

    /// Returns the cached local calendar day for `now`, computing
    /// `chrono::Local` only when `now` changes.
    fn local_day(&mut self, now: i64) -> NaiveDate {
        if let Some((cached_now, day)) = self.local_day_cache
            && cached_now == now
        {
            return day;
        }

        let day = format::local_date(now);

        self.local_day_cache = Some((now, day));

        day
    }

    /// Returns the cached thread header for `(node, header_rev)` (`channels`
    /// rev for channels, `contacts` rev for direct threads), refreshing from
    /// SQLite only on domain cache miss.
    fn cached_header(&mut self, cx: &App) -> ChatCacheHeader {
        let (node, h_rev) = {
            let ui = self.ui.read(cx);

            (
                ui.node.clone(),
                header_rev(&ui.store_revisions(), &self.target.thread),
            )
        };
        let key = (node.clone(), h_rev);

        if let Some((cached_key, header)) = &self.header_cache
            && *cached_key == key
        {
            return header.clone();
        }

        let header = match node.as_deref() {
            Some(node_id) => {
                #[cfg(test)]
                self.header_reloads.set(self.header_reloads.get() + 1);

                let ui = self.ui.read(cx);

                header_for(&ui.store, node_id, &self.target.thread)
            }
            None => ChatCacheHeader {
                title: String::new(),
                detail: None,
                channel_slot: None,
                channel_kind: None,
            },
        };

        self.header_cache = Some((key, header.clone()));
        self.write_chat_cache(cx);

        header
    }

    /// Returns the current [`NotifyMode`] of this thread, reading from
    /// [`Ui::cached_threads`] without extra SQLite queries whenever present and
    /// falling back to a `threads`-revision-cached store lookup for empty DMs.
    fn current_notify_mode(&mut self, cx: &App) -> NotifyMode {
        let ui = self.ui.read(cx);

        if let Some(summary) = ui
            .cached_threads()
            .iter()
            .find(|t| t.thread == self.target.thread)
        {
            return summary.notify;
        }

        let key = (ui.node.clone(), ui.store_revisions().threads);

        if let Some((cached_key, mode)) = &self.notify_cache
            && *cached_key == key
        {
            return *mode;
        }

        let mode = ui.node.as_deref().map_or(NotifyMode::Default, |node| {
            ui.store
                .notify_mode(node, &self.target.thread)
                .unwrap_or_else(|e| {
                    tracing::warn!("read notify mode: {e}");
                    NotifyMode::Default
                })
        });

        self.notify_cache = Some((key, mode));

        mode
    }

    /// Schedules an open-thread read marker update when `latest_in` advanced
    /// past `self.seen` while the window is focused.
    fn maybe_mark_read(&mut self, latest_in: Option<i64>, window: &mut Window) {
        if latest_in == self.seen {
            return;
        }

        let previous = self.seen;

        self.seen = latest_in;

        if should_mark_read(previous, latest_in, window_focused()) {
            let ui = self.ui.clone();
            let expected_target = self.target.clone();

            window.on_next_frame(move |_, cx| {
                if !window_focused() {
                    return;
                }

                ui.update(cx, |ui, cx| {
                    if ui.view == View::Thread(expected_target.thread.clone())
                        && ui.node == expected_target.node
                        && ChatTarget::of(
                            &ui.store,
                            ui.node.clone(),
                            expected_target.thread.clone(),
                        ) == expected_target
                    {
                        ui.mark_read(&expected_target.thread, cx);
                    }
                });
            });
        }
    }

    /// Diffs `new_rows` against `self.rows`, splices and remeasures
    /// `self.list_state`, installs `new_rows`, and returns whether the row key
    /// sequence changed structurally.
    fn apply_rebuilt_rows(&mut self, new_rows: Vec<ChatRow>) -> bool {
        let old_len = self.rows.len();
        let new_len = new_rows.len();
        let structural_change;

        if old_len == 0 {
            self.list_state.reset(new_len);
            structural_change = new_len > 0;
        } else {
            let (prefix, suffix) = row_key_diff(&self.rows, &new_rows);

            if prefix == old_len && old_len == new_len {
                structural_change = false;

                for (ix, (old_row, new_row)) in self.rows.iter().zip(&new_rows).enumerate() {
                    if old_row != new_row {
                        self.list_state.remeasure_items(ix..ix + 1);
                    }
                }
            } else {
                structural_change = true;
                self.list_state
                    .splice(prefix..(old_len - suffix), new_len - prefix - suffix);

                for ix in 0..prefix {
                    if self.rows[ix] != new_rows[ix] {
                        self.list_state.remeasure_items(ix..ix + 1);
                    }
                }

                for k in 0..suffix {
                    let old_ix = old_len - 1 - k;
                    let new_ix = new_len - 1 - k;

                    if self.rows[old_ix] != new_rows[new_ix] {
                        self.list_state.remeasure_items(new_ix..new_ix + 1);
                    }
                }
            }
        }

        self.rows = new_rows;

        structural_change
    }

    /// Updates `last_newest`, auto-scrolls or increments `unseen_below`, and
    /// restores the reading anchor when scrolled up after a structural row
    /// update.
    fn finish_scroll_after_sync(
        &mut self,
        structural_change: bool,
        was_scrolled_up: bool,
        old_anchor: Option<(ChatRowKey, Pixels)>,
        old_first_msg_id: Option<i64>,
        has_new_out: bool,
        new_in_count: usize,
    ) {
        if self.opening {
            return;
        }

        self.last_newest = self.messages.last().map(|m| m.id);

        let scrolled_to_end = if has_new_out {
            self.list_state.scroll_to_end();
            self.unseen_below = 0;
            true
        } else if new_in_count > 0 {
            if !was_scrolled_up {
                self.list_state.scroll_to_end();
                self.unseen_below = 0;
                true
            } else {
                self.unseen_below += new_in_count;
                false
            }
        } else {
            false
        };

        if structural_change
            && was_scrolled_up
            && !scrolled_to_end
            && let Some(anchor) = old_anchor
            && let Some(restored) = resolve_anchor(anchor, old_first_msg_id, &self.rows)
        {
            self.list_state.scroll_to(restored);
        }
    }

    /// Refreshes [`Self::rows`] and updates [`Self::list_state`] using
    /// split-revision checks:
    /// - identical cache key: zero queries, zero row work;
    /// - theme or local-day change only: in-memory rebuild with zero queries;
    /// - `message_inserts` growth only (with `reveal.is_none()`): incremental
    ///   `messages_since` append (in-place splice within `limit`, or in-memory
    ///   bounded-window eviction when exceeding `limit`);
    /// - status/channel/limit/node change: single-query `messages_page` reload.
    fn sync_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (node, revs, now) = {
            let ui = self.ui.read(cx);

            (ui.node.clone(), ui.store_revisions(), ui.now)
        };
        let local_day = self.local_day(now);
        let theme_sig = ThemeSig::from_theme(cx.theme());
        let limit = self.limit.get();
        let cache_key = RowsCacheKey {
            node: node.clone(),
            message_inserts_rev: revs.message_inserts,
            message_statuses_rev: revs.message_statuses,
            channels_rev: revs.channels,
            limit,
            local_day,
            theme: theme_sig,
        };

        if self.rows_cache_key.as_ref() == Some(&cache_key) {
            return;
        }

        let is_channel = matches!(self.target.thread, ThreadId::Channel(_));

        // Pure display refresh (midnight rollover or theme switch): rebuild
        // rows from `self.messages` in memory with zero SQLite queries.
        if let Some(prev) = &self.rows_cache_key
            && prev.node == cache_key.node
            && prev.message_inserts_rev == cache_key.message_inserts_rev
            && prev.message_statuses_rev == cache_key.message_statuses_rev
            && prev.channels_rev == cache_key.channels_rev
            && prev.limit == cache_key.limit
        {
            let new_rows = build_rows(&self.messages, self.has_older, is_channel, now, &theme_sig);

            self.apply_rebuilt_rows(new_rows);
            self.rows_cache_key = Some(cache_key);

            return;
        }

        let can_incremental = self.reveal.is_none()
            && self.last_newest.is_some()
            && self.messages.last().map(|m| m.id) == self.last_newest
            && node.is_some()
            && self.rows_cache_key.as_ref().is_some_and(|prev| {
                prev.node == cache_key.node
                    && prev.message_statuses_rev == cache_key.message_statuses_rev
                    && prev.channels_rev == cache_key.channels_rev
                    && prev.limit == cache_key.limit
                    && prev.local_day == cache_key.local_day
                    && prev.theme == cache_key.theme
                    && cache_key.message_inserts_rev > prev.message_inserts_rev
            });

        if can_incremental {
            let node_id = node.as_deref().expect("checked above");
            let last_id = self.last_newest.expect("checked above");
            #[cfg(test)]
            self.incremental_queries
                .set(self.incremental_queries.get() + 1);
            let new_msgs = self
                .ui
                .read(cx)
                .store
                .messages_since(node_id, &self.target.thread, last_id)
                .unwrap_or_else(|e| {
                    tracing::warn!("read messages since {last_id}: {e}");
                    Vec::new()
                });

            if new_msgs.is_empty() {
                #[cfg(test)]
                self.last_incremental_splice.set(None);
                self.messages_revs = (revs.message_inserts, revs.message_statuses, revs.channels);
                self.rows_cache_key = Some(cache_key);
                self.write_chat_cache(cx);

                return;
            }

            let old_len = self.rows.len();
            let was_scrolled_up = is_scrolled_up(&self.list_state, old_len);
            let old_top = self.list_state.logical_scroll_top();
            let old_anchor = self
                .rows
                .get(old_top.item_ix)
                .map(|row| (row.key(), old_top.offset_in_item));
            let old_first_msg_id = first_message_id(&self.rows);

            let latest_in = newest_incoming(&new_msgs).or(self.seen);
            self.maybe_mark_read(latest_in, window);

            let mut new_in_count: usize = 0;
            let mut has_new_out = false;

            if !self.opening {
                for message in &new_msgs {
                    match message.direction {
                        Direction::Out => has_new_out = true,
                        Direction::In => new_in_count += 1,
                    }
                }
            }

            let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
            let structural_change = if self.messages.len() + new_msgs.len() <= limit_usize {
                let old_last_ix = self.rows.len() - 1;
                let prev_msg = self
                    .messages
                    .last()
                    .expect("non-empty when last_newest is Some")
                    .clone();
                let prev_day = format::local_date(format::display_ts(&prev_msg));
                let new_days: Vec<(i64, NaiveDate)> = new_msgs
                    .iter()
                    .map(|m| {
                        let ts = format::display_ts(m);

                        (ts, format::local_date(ts))
                    })
                    .collect();

                if clusters_with(&prev_msg, &new_msgs[0], prev_day, new_days[0].1)
                    && let Some(ChatRow::Bubble(old_last)) = self.rows.get_mut(old_last_ix)
                {
                    old_last.cluster_end = false;
                    self.list_state
                        .remeasure_items(old_last_ix..old_last_ix + 1);
                }

                let mut added_rows = Vec::with_capacity(new_msgs.len() + 2);
                let mut name_palette: HashMap<String, BubbleColors> = HashMap::new();

                for (i, message) in new_msgs.iter().enumerate() {
                    let (ts, day) = new_days[i];
                    let (adj_prev, adj_prev_day) = if i == 0 {
                        (&prev_msg, prev_day)
                    } else {
                        (&new_msgs[i - 1], new_days[i - 1].1)
                    };

                    if day != adj_prev_day {
                        added_rows.push(ChatRow::Day {
                            first_msg_id: message.id,
                            label: SharedString::from(format::day_label(now, ts)),
                        });
                    }

                    let cluster_start = !clusters_with(adj_prev, message, adj_prev_day, day);
                    let cluster_end = i + 1 == new_msgs.len()
                        || !clusters_with(message, &new_msgs[i + 1], day, new_days[i + 1].1);
                    let clock = SharedString::from(format::clock(ts));
                    let outgoing = message.direction == Direction::Out;
                    let sender_colors = (is_channel && !outgoing)
                        .then_some(message.sender.as_deref())
                        .flatten()
                        .map(|name| {
                            *name_palette
                                .entry(name.to_string())
                                .or_insert_with(|| sender_colors_for(name, &theme_sig))
                        });

                    added_rows.push(ChatRow::Bubble(CachedBubble {
                        message: message.clone(),
                        clock,
                        sender_colors,
                        cluster_start,
                        cluster_end,
                    }));
                }

                let added_count = added_rows.len();

                self.messages.extend(new_msgs);
                self.rows.extend(added_rows);
                self.list_state.splice(old_len..old_len, added_count);
                #[cfg(test)]
                self.last_incremental_splice.set(Some(added_count));

                added_count > 0
            } else {
                self.messages.extend(new_msgs);

                let excess = self.messages.len() - limit_usize;

                self.messages.drain(..excess);
                self.has_older = true;

                let new_rows = build_rows(&self.messages, true, is_channel, now, &theme_sig);

                #[cfg(test)]
                self.last_incremental_splice.set(None);

                self.apply_rebuilt_rows(new_rows)
            };

            self.messages_revs = (revs.message_inserts, revs.message_statuses, revs.channels);
            self.rows_cache_key = Some(cache_key);
            self.write_chat_cache(cx);
            self.finish_scroll_after_sync(
                structural_change,
                was_scrolled_up,
                old_anchor,
                old_first_msg_id,
                has_new_out,
                new_in_count,
            );

            return;
        }

        // Capture scroll state and visual anchor BEFORE mutating `self.rows` or
        // `self.list_state`.
        let old_len = self.rows.len();
        let was_scrolled_up = is_scrolled_up(&self.list_state, old_len);
        let old_top = self.list_state.logical_scroll_top();
        let old_anchor = self
            .rows
            .get(old_top.item_ix)
            .map(|row| (row.key(), old_top.offset_in_item));
        let old_first_msg_id = first_message_id(&self.rows);

        let page = match node.as_deref() {
            Some(node_id) => {
                #[cfg(test)]
                self.full_page_reloads.set(self.full_page_reloads.get() + 1);

                let ui = self.ui.read(cx);

                load_page(
                    &ui.store,
                    node_id,
                    &self.target.thread,
                    self.reveal,
                    &self.limit,
                )
            }
            None => MessagePage {
                messages: Vec::new(),
                has_older: false,
            },
        };

        self.maybe_mark_read(newest_incoming(&page.messages), window);

        let mut new_in_count: usize = 0;
        let mut has_new_out = false;

        if !self.opening {
            match self.last_newest {
                Some(prev_max) => {
                    for message in page.messages.iter().rev().take_while(|m| m.id > prev_max) {
                        match message.direction {
                            Direction::Out => has_new_out = true,
                            Direction::In => new_in_count += 1,
                        }
                    }
                }
                None => {
                    for message in &page.messages {
                        match message.direction {
                            Direction::Out => has_new_out = true,
                            Direction::In => new_in_count += 1,
                        }
                    }
                }
            }
        }

        self.messages = page.messages;
        self.has_older = page.has_older;

        let new_rows = build_rows(&self.messages, self.has_older, is_channel, now, &theme_sig);
        let structural_change = self.apply_rebuilt_rows(new_rows);

        self.messages_revs = (revs.message_inserts, revs.message_statuses, revs.channels);
        self.rows_cache_key = Some(RowsCacheKey {
            limit: self.limit.get(),
            ..cache_key
        });
        self.write_chat_cache(cx);
        self.finish_scroll_after_sync(
            structural_change,
            was_scrolled_up,
            old_anchor,
            old_first_msg_id,
            has_new_out,
            new_in_count,
        );
    }

    /// Renders a single virtualized row at `ix` inside `gpui_kit::list`.
    fn render_row(
        &self,
        ix: usize,
        chat: &Entity<Chat>,
        _window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let Some(row) = self.rows.get(ix) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let secondary = theme.secondary;
        let border = theme.border;

        match row {
            ChatRow::LoadOlder => {
                let chat_load = chat.clone();

                div()
                    .w_full()
                    .px(views::GUTTER)
                    .py(px(6.))
                    .flex()
                    .justify_center()
                    .child(views::labelled(
                        Button::new("load-older")
                            .secondary()
                            .small()
                            .label("Load older messages")
                            .on_click(move |_, window, cx| {
                                chat_load.update(cx, |this, cx| this.load_older(window, cx));
                            }),
                        "Load older messages",
                    ))
                    .into_any_element()
            }
            ChatRow::Day { label, .. } => div()
                .w_full()
                .px(views::GUTTER)
                .pt(px(12.))
                .pb(px(6.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().flex_1().h(px(1.)).bg(border))
                .child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .py(px(2.))
                        .rounded_full()
                        .bg(secondary)
                        .border_1()
                        .border_color(border)
                        .text_size(views::TEXT_CAPTION)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(views::text(label.clone())),
                )
                .child(div().flex_1().h(px(1.)).bg(border))
                .into_any_element(),
            ChatRow::Bubble(cached) => {
                let is_channel = matches!(self.target.thread, ThreadId::Channel(_));
                let top_pad = if cached.cluster_start {
                    px(10.)
                } else {
                    px(2.)
                };
                let bottom_pad = if cached.cluster_end { px(2.) } else { px(0.) };

                div()
                    .w_full()
                    .group("msg-row")
                    .px(views::GUTTER)
                    .pt(top_pad)
                    .pb(bottom_pad)
                    .flex()
                    .flex_col()
                    .child(Bubble {
                        ui: self.ui.clone(),
                        chat: chat.clone(),
                        cached: cached.clone(),
                        is_channel,
                        node: self.target.node.clone(),
                        flash: self.flash == Some(cached.message.id),
                    })
                    .into_any_element()
            }
        }
    }

    /// Renders the open message right-click context menu, if any.
    fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.clone()?;
        let focus_handle = self.menu_focus.as_ref()?.clone();
        let mut items: Vec<AnyElement> = Vec::new();
        let copy_text = menu.text;

        items.push(
            menu_button("msg-copy", AssetIconName::Copy, "Copy message")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ui.update(cx, |ui, cx| ui.copy(&copy_text, cx));
                    this.close_menu(window, cx);
                }))
                .into_any_element(),
        );

        if let Some(sender) = menu.mention_sender {
            let label = format!("Mention @{sender}");

            items.push(
                menu_button("msg-mention", AssetIconName::AtSign, label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_menu(window, cx);
                        this.composer.update(cx, |composer, cx| {
                            composer.insert_mention(&sender, window, cx)
                        });
                    }))
                    .into_any_element(),
            );
        }

        if menu.can_retry {
            let message_id = menu.message_id;

            items.push(
                menu_button("msg-retry", AssetIconName::RotateCcw, "Retry")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(node) = &this.target.node {
                            this.ui.read(cx).send_guarded(
                                node,
                                Guard::Node,
                                Command::Retry { message_id },
                            );
                        }

                        this.close_menu(window, cx);
                    }))
                    .into_any_element(),
            );
        }

        let chat = cx.entity().clone();

        Some(
            views::confirm::context_menu(
                "msg-menu",
                PRIORITY_MSG_MENU,
                menu.at,
                &focus_handle,
                move |window, cx| {
                    chat.update(cx, |this, cx| this.close_menu(window, cx));
                },
                items,
                cx,
            )
            .into_any_element(),
        )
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

    /// Returns a strong handle to the mounted [`Composer`] entity for headless
    /// UI tests verifying retired-composer deactivation.
    #[cfg(test)]
    pub(crate) fn composer_entity(&self) -> Entity<Composer> {
        self.composer.clone()
    }

    /// Returns a clone of the virtualized [`ListState`] for headless UI tests.
    #[cfg(test)]
    pub(crate) fn list_state(&self) -> ListState {
        self.list_state.clone()
    }

    /// Returns the ids of all currently loaded messages in chronological order.
    #[cfg(test)]
    pub(crate) fn loaded_message_ids(&self) -> Vec<i64> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                ChatRow::Bubble(b) => Some(b.message.id),
                _ => None,
            })
            .collect()
    }

    /// Returns the day separator labels currently in [`Self::rows`].
    #[cfg(test)]
    pub(crate) fn day_labels(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                ChatRow::Day { label, .. } => Some(label.to_string()),
                _ => None,
            })
            .collect()
    }

    /// Returns the shared counter incremented when a queued reveal-center
    /// callback drops due to stale identity or unmount.
    #[cfg(test)]
    pub(crate) fn reveal_center_dropped(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.reveal_center_dropped)
    }

    /// Number of SQLite header lookups performed by this chat instance.
    #[cfg(test)]
    pub(crate) fn header_reloads(&self) -> u64 {
        self.header_reloads.get()
    }

    /// Number of full `messages_page` SQLite queries performed by this chat instance.
    #[cfg(test)]
    pub(crate) fn full_page_reloads(&self) -> u64 {
        self.full_page_reloads.get()
    }

    /// Number of incremental `messages_since` SQLite queries performed by this chat instance.
    #[cfg(test)]
    pub(crate) fn incremental_queries(&self) -> u64 {
        self.incremental_queries.get()
    }

    /// Exact row count passed to `list_state.splice` by the most recent
    /// incremental append within `limit`.
    #[cfg(test)]
    pub(crate) fn last_incremental_splice(&self) -> Option<usize> {
        self.last_incremental_splice.get()
    }

    /// Number of virtualized rows currently in [`Self::rows`].
    #[cfg(test)]
    pub(crate) fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Whether older messages exist before the currently loaded window.
    #[cfg(test)]
    pub(crate) fn has_older(&self) -> bool {
        self.has_older
    }

    /// Whether `self.rows` matches a fresh full `build_rows` over `self.messages`.
    #[cfg(test)]
    pub(crate) fn rows_match_full_rebuild(&self, cx: &App) -> bool {
        let is_channel = matches!(self.target.thread, ThreadId::Channel(_));
        let now = self.ui.read(cx).now;
        let theme_sig = ThemeSig::from_theme(cx.theme());
        let rebuilt = build_rows(&self.messages, self.has_older, is_channel, now, &theme_sig);

        self.rows == rebuilt
    }

    /// Returns `(cluster_start, cluster_end)` for loaded message `id`, if present.
    #[cfg(test)]
    pub(crate) fn cluster_flags(&self, id: i64) -> Option<(bool, bool)> {
        self.rows.iter().find_map(|row| match row {
            ChatRow::Bubble(b) if b.message.id == id => Some((b.cluster_start, b.cluster_end)),
            _ => None,
        })
    }

    /// Returns the shared counter incremented when a deferred scroll-check
    /// callback drops after unmount.
    #[cfg(test)]
    pub(crate) fn scroll_check_dropped(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.scroll_check_dropped)
    }

    /// Returns the shared counter incremented when a deferred scroll-check
    /// callback executes on a live chat entity.
    #[cfg(test)]
    pub(crate) fn scroll_check_ran(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.scroll_check_ran)
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        if let Some(handle) = self.menu_focus.take() {
            self.layers.remove(&handle);
        }
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(handle) = &self.menu_focus {
            self.layers.push(PRIORITY_MSG_MENU, handle.clone());
        }

        self.sync_rows(window, cx);

        let header = self.cached_header(cx);
        let notify_mode = self.current_notify_mode(cx);

        if self.opening {
            self.opening = false;
            self.last_newest = newest_message_id(&self.rows);

            let ids: Vec<i64> = self
                .rows
                .iter()
                .filter_map(|row| match row {
                    ChatRow::Bubble(b) => Some(b.message.id),
                    _ => None,
                })
                .collect();

            match scroll_target(self.reveal, &ids) {
                ScrollTarget::Message(id) => {
                    if let Some(row_ix) = self
                        .rows
                        .iter()
                        .position(|r| r.key() == ChatRowKey::Message(id))
                    {
                        self.list_state.scroll_to_reveal_item(row_ix);

                        let weak = cx.entity().downgrade();
                        let expected_target = self.target.clone();
                        let ui = self.ui.clone();
                        #[cfg(test)]
                        let dropped = Rc::clone(&self.reveal_center_dropped);

                        window.on_next_frame(move |window, cx| {
                            let Some(chat) = weak.upgrade() else {
                                #[cfg(test)]
                                dropped.set(dropped.get() + 1);
                                return;
                            };
                            let still_valid = {
                                let ui = ui.read(cx);

                                ui.view == View::Thread(expected_target.thread.clone())
                                    && ui.node == expected_target.node
                                    && ChatTarget::of(
                                        &ui.store,
                                        ui.node.clone(),
                                        expected_target.thread.clone(),
                                    ) == expected_target
                                    && chat.read(cx).rows.get(row_ix).map(ChatRow::key)
                                        == Some(ChatRowKey::Message(id))
                            };

                            if !still_valid {
                                #[cfg(test)]
                                dropped.set(dropped.get() + 1);
                                return;
                            }

                            let list_state = chat.read(cx).list_state.clone();
                            let viewport = list_state.viewport_bounds();

                            if let Some(row_bounds) = list_state.bounds_for_item(row_ix) {
                                list_state.scroll_by(row_bounds.center().y - viewport.center().y);
                                window.refresh();
                            }
                        });
                    } else {
                        self.list_state.scroll_to_end();
                        self.unseen_below = 0;
                    }
                }
                ScrollTarget::Bottom => {
                    self.list_state.scroll_to_end();
                    self.unseen_below = 0;
                }
            }
        }

        let scrolled_up = is_scrolled_up(&self.list_state, self.rows.len());

        self.last_scrolled_up = scrolled_up;

        if !scrolled_up {
            self.unseen_below = 0;
        }

        let unseen_below = self.unseen_below;
        let show_jump = scrolled_up || unseen_below > 0;
        let empty = self.rows.is_empty();
        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let ChatCacheHeader {
            title,
            detail,
            channel_slot: _,
            channel_kind,
        } = header;
        let is_channel = matches!(self.target.thread, ThreadId::Channel(_));
        let header_badge: AnyElement = if is_channel {
            let (icon_name, accent) = match channel_kind {
                Some("Public") => (AssetIconName::Radio, primary),
                Some("Hashtag") => (AssetIconName::Hash, views::categorical_color(&title, theme)),
                _ => (AssetIconName::Lock, theme.magenta),
            };
            let pill = format::pill_colors(accent, bg);

            div()
                .flex_none()
                .w(px(26.))
                .h(px(26.))
                .rounded(px(7.))
                .bg(pill.bg)
                .border_1()
                .border_color(pill.border)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    views::extra_icon(icon_name)
                        .with_size(px(14.))
                        .text_color(pill.fg),
                )
                .into_any_element()
        } else {
            views::monogram_avatar(&title, 26., bg, cx).into_any_element()
        };
        let is_muted = notify_mode == NotifyMode::Mute;
        let mute_tip = if is_muted {
            "Unmute conversation"
        } else {
            "Mute conversation"
        };
        let mute_icon = if is_muted {
            AssetIconName::BellOff
        } else {
            AssetIconName::Bell
        };
        let next_notify = if is_muted {
            NotifyMode::Default
        } else {
            NotifyMode::Mute
        };
        let ui_mute = self.ui.clone();
        let mute_thread = self.target.thread.clone();
        let ui_unread = self.ui.clone();
        let unread_thread = self.target.thread.clone();
        let chat_rows = cx.entity().clone();
        let menu = self.render_menu(cx);
        let empty_circle = format::pill_colors(primary, bg);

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
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(border)
                    .child(header_badge)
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
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                Button::new("chat-toggle-mute")
                                    .ghost()
                                    .small()
                                    .icon(views::extra_icon(mute_icon))
                                    .when(is_muted, |b| b.text_color(muted))
                                    .accessibility_label(mute_tip)
                                    .tooltip(mute_tip)
                                    .on_click(move |_, _, cx| {
                                        ui_mute.update(cx, |ui, cx| {
                                            ui.set_notify(&mute_thread, next_notify, cx);
                                        });
                                    }),
                            )
                            .child(views::labelled(
                                Button::new("mark-unread")
                                    .ghost()
                                    .small()
                                    .label("Mark as unread")
                                    .on_click(move |_, _, cx| {
                                        ui_unread.update(cx, |ui, cx| {
                                            ui.mark_unread(&unread_thread, cx);
                                        });
                                    }),
                                "Mark as unread",
                            )),
                    ),
            )
            .child(
                div()
                    .id("msgs")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .when(empty, |d| {
                        d.flex().items_center().justify_center().child(
                            div()
                                .id("msgs-empty")
                                .test_support()
                                .m_auto()
                                .p(px(24.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .w(px(48.))
                                        .h(px(48.))
                                        .rounded_full()
                                        .bg(empty_circle.bg)
                                        .border_1()
                                        .border_color(empty_circle.border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            views::extra_icon(AssetIconName::MessageSquare)
                                                .with_size(px(22.))
                                                .text_color(empty_circle.fg),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(views::TEXT_TITLE)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(fg)
                                        .child(views::text("No messages yet")),
                                )
                                .child(
                                    div()
                                        .text_size(views::TEXT_CAPTION)
                                        .text_color(muted)
                                        .child(views::text("Type below to send a message")),
                                ),
                        )
                    })
                    .when(!empty, |d| {
                        d.child(
                            list(self.list_state.clone(), move |ix, window, cx| {
                                chat_rows.read(cx).render_row(ix, &chat_rows, window, cx)
                            })
                            .size_full(),
                        )
                    })
                    .vertical_scrollbar(&self.list_state)
                    .when(show_jump, |d| {
                        let jump_label = match unseen_below {
                            0 => "Jump to latest".to_string(),
                            1 => "1 new message ↓".to_string(),
                            n => format!("{n} new messages ↓"),
                        };

                        d.child(
                            div()
                                .absolute()
                                .right(px(16.))
                                .bottom(px(12.))
                                .child(views::labelled(
                                    Button::new("jump-latest")
                                        .primary()
                                        .small()
                                        .shadow_md()
                                        .label(jump_label.clone())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.list_state.scroll_to_end();
                                            this.unseen_below = 0;
                                            cx.notify();
                                        })),
                                    jump_label,
                                )),
                        )
                    }),
            )
            .child(self.composer.clone())
            .when_some(menu, |d, m| d.child(m))
    }
}

/// A left-aligned menu item button with a leading icon whose visible text is
/// recorded for UI tests.
fn menu_button(
    id: impl Into<ElementId>,
    icon: AssetIconName,
    label: impl Into<SharedString>,
) -> Button {
    let label: SharedString = label.into();

    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .icon(views::extra_icon(icon))
        .accessibility_label(label.clone())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .child(views::text(label)),
        )
}

/// One message bubble, rendered inside a virtualized row of the message list.
#[derive(IntoElement)]
struct Bubble {
    /// Shared application state for copying and retrying failed sends.
    ui: Entity<Ui>,
    /// Parent chat entity for opening the bubble right-click menu and mentions.
    chat: Entity<Chat>,
    /// Pre-computed message data, clock, cluster flags, and sender colors.
    cached: CachedBubble,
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
            chat,
            cached,
            is_channel,
            node,
            flash,
        } = self;
        let CachedBubble {
            message,
            clock,
            sender_colors,
            cluster_start,
            cluster_end,
        } = cached;
        let hover: SharedString = format::hover_title(&message).into();
        let outgoing = message.direction == Direction::Out;
        let sender = (is_channel && !outgoing)
            .then(|| message.sender.clone())
            .flatten();
        let mention_sender = sender
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let glyph = format::status_glyph(message.status);
        let status_tip = status_tooltip(message.status);
        let failed = message.status == DeliveryStatus::Failed;
        let show_meta = cluster_end || failed;
        let id = message.id;
        let row_id = u64::try_from(id).unwrap_or(0);
        let menu_text = message.text.clone();
        let copy_text = message.text.clone();
        let can_retry = outgoing && failed;
        let theme = cx.theme();
        let bg = theme.background;
        let secondary = theme.secondary;
        let popover = theme.popover;
        let border = theme.border;
        let primary = theme.primary;
        let primary_fg = theme.primary_foreground;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let (bubble_bg, bubble_border, bubble_fg) = if outgoing {
            (primary, None, primary_fg)
        } else if let Some(colors) = sender_colors {
            (colors.tint, Some(colors.border), fg)
        } else {
            (secondary, Some(border), fg)
        };
        let outer_r = views::RADIUS_CARD;
        let inner_r = px(4.);
        let (r_tl, r_tr, r_bl, r_br) = if outgoing {
            (
                outer_r,
                if cluster_start { outer_r } else { inner_r },
                outer_r,
                if cluster_end { outer_r } else { inner_r },
            )
        } else {
            (
                if cluster_start { outer_r } else { inner_r },
                outer_r,
                if cluster_end { outer_r } else { inner_r },
                outer_r,
            )
        };
        let bubble = div()
            .id(("bubble", row_id))
            .test_support()
            .px(px(12.))
            .py(px(8.))
            .rounded_tl(r_tl)
            .rounded_tr(r_tr)
            .rounded_bl(r_bl)
            .rounded_br(r_br)
            .bg(bubble_bg)
            .when_some(bubble_border, |d, c| d.border_1().border_color(c))
            .text_color(bubble_fg)
            .aria_description(hover.clone())
            .tooltip(move |window, cx| {
                let tip = hover.clone();

                Tooltip::element(move |_, _| views::text(tip.clone())).build(window, cx)
            })
            .child(views::text(message.text));

        let ui_copy = ui.clone();
        let chat_mention = chat.clone();
        let quick_mention_sender = mention_sender.clone();
        let ui_quick_retry = ui.clone();
        let quick_retry_node = node.clone();
        let quick_actions = div()
            .id(("quick-actions", row_id))
            .test_support()
            .flex_none()
            .invisible()
            .group_hover("msg-row", |s| s.visible())
            .bg(popover)
            .border_1()
            .border_color(border)
            .rounded(views::RADIUS_CONTROL)
            .shadow_sm()
            .p(px(2.))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                Button::new(("quick-copy", row_id))
                    .ghost()
                    .xsmall()
                    .icon(views::extra_icon(AssetIconName::Copy))
                    .accessibility_label("Copy message")
                    .tooltip("Copy message")
                    .on_click(move |_, _, cx| {
                        ui_copy.update(cx, |ui, cx| ui.copy(&copy_text, cx));
                    }),
            )
            .when_some(quick_mention_sender, |d, mention| {
                let label = format!("Mention @{mention}");

                d.child(
                    Button::new(("quick-mention", row_id))
                        .ghost()
                        .xsmall()
                        .icon(views::extra_icon(AssetIconName::AtSign))
                        .accessibility_label(label.clone())
                        .tooltip(label)
                        .on_click(move |_, window, cx| {
                            chat_mention.update(cx, |this, cx| {
                                this.composer.update(cx, |composer, cx| {
                                    composer.insert_mention(&mention, window, cx)
                                });
                            });
                        }),
                )
            })
            .when(can_retry, |d| {
                d.child(
                    Button::new(("quick-retry", row_id))
                        .ghost()
                        .xsmall()
                        .icon(views::extra_icon(AssetIconName::RotateCcw))
                        .accessibility_label("Retry message")
                        .tooltip("Retry")
                        .on_click(move |_, _, cx| {
                            if let Some(node) = &quick_retry_node {
                                ui_quick_retry.read(cx).send_guarded(
                                    node,
                                    Guard::Node,
                                    Command::Retry { message_id: id },
                                );
                            }
                        }),
                )
            });

        let avatar_name = (is_channel && !outgoing).then(|| sender.clone()).flatten();
        let sender_header = cluster_start.then(|| sender.zip(sender_colors)).flatten();
        let bubble_col = div()
            .min_w_0()
            .flex()
            .flex_col()
            .when(outgoing, |d| d.items_end())
            .when(!outgoing, |d| d.items_start())
            .when_some(sender_header, |d, (sender, colors)| {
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
            .when(show_meta, |d| {
                d.child(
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
                                    .id(("msg-status", row_id))
                                    .test_support()
                                    .when(failed, |d| {
                                        d.text_color(danger).font_weight(FontWeight::BOLD)
                                    })
                                    .when_some(status_tip, |d, tip| {
                                        d.aria_description(tip).tooltip(move |window, cx| {
                                            Tooltip::element(move |_, _| views::text(tip))
                                                .build(window, cx)
                                        })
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
            });

        let msg_block = div()
            .id(("msg", row_id))
            .test_support()
            .relative()
            .flex()
            .max_w(relative(0.7))
            .on_mouse_down(MouseButton::Right, move |evt, window, cx| {
                cx.stop_propagation();

                let menu = MsgMenu {
                    message_id: id,
                    text: menu_text.clone(),
                    mention_sender: mention_sender.clone(),
                    can_retry,
                    at: (f64::from(evt.position.x), f64::from(evt.position.y)),
                };

                chat.update(cx, |this, cx| this.open_menu(menu, window, cx));
            })
            .when(!outgoing, |d| {
                d.child(
                    div()
                        .id(("incoming", row_id))
                        .test_support()
                        .absolute()
                        .size_0(),
                )
            })
            .when(sender_colors.is_some(), |d| {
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
            });

        let msg_block = if is_channel && !outgoing {
            msg_block
                .flex_row()
                .items_start()
                .gap(px(8.))
                .child(if cluster_start {
                    if let Some(name) = avatar_name.as_deref() {
                        div()
                            .flex_none()
                            .pt(px(2.))
                            .child(views::monogram_avatar(name, 28., bg, cx))
                    } else {
                        div().flex_none().w(px(28.)).h(px(1.))
                    }
                } else {
                    div().flex_none().w(px(28.)).h(px(1.))
                })
                .child(bubble_col)
        } else {
            msg_block
                .flex_col()
                .when(outgoing, |d| d.items_end())
                .when(!outgoing, |d| d.items_start())
                .child(bubble_col)
        };

        let row = div().w_full().flex().items_start().gap(px(6.));

        if outgoing {
            row.justify_end().child(quick_actions).child(msg_block)
        } else {
            row.child(msg_block).child(quick_actions)
        }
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

    mod status_tooltip {
        use super::*;

        #[test]
        fn should_describe_each_outgoing_delivery_status() {
            assert_eq!(status_tooltip(DeliveryStatus::Pending), Some("Sending…"));
            assert_eq!(status_tooltip(DeliveryStatus::Sent), Some("Sent"));
            assert_eq!(status_tooltip(DeliveryStatus::Delivered), Some("Delivered"));
            assert_eq!(
                status_tooltip(DeliveryStatus::Failed),
                Some("Failed to send")
            );
            assert_eq!(status_tooltip(DeliveryStatus::Received), None);
        }
    }

    mod chat_craft_and_perf {
        use super::*;

        fn sample_msg(id: i64, direction: Direction, sender: Option<&str>, ts: u32) -> Message {
            Message {
                id,
                thread: ThreadId::Channel(0),
                direction,
                sender: sender.map(str::to_string),
                text: format!("msg {id}"),
                sender_ts: ts,
                received_at: i64::from(ts),
                path_len: None,
                snr: None,
                status: DeliveryStatus::Received,
            }
        }

        #[test]
        fn clusters_with_rules() {
            let day_a = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
            let day_b = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
            let base = 1_765_000_000_u32;

            let m0 = sample_msg(1, Direction::In, Some("Alice"), base);
            let m_same_ts = sample_msg(2, Direction::In, Some("Alice"), base);
            let m_300 = sample_msg(3, Direction::In, Some("Alice"), base + 300);
            let m_301 = sample_msg(4, Direction::In, Some("Alice"), base + 301);
            let m_back = sample_msg(5, Direction::In, Some("Alice"), base - 1);
            let m_other_sender = sample_msg(6, Direction::In, Some("Bob"), base + 10);
            let m_no_sender = sample_msg(7, Direction::In, None, base + 10);
            let m_out = sample_msg(8, Direction::Out, Some("Alice"), base + 10);

            assert!(clusters_with(&m0, &m_same_ts, day_a, day_a));
            assert!(clusters_with(&m0, &m_300, day_a, day_a));
            assert!(!clusters_with(&m0, &m_301, day_a, day_a));
            assert!(!clusters_with(&m0, &m_same_ts, day_a, day_b));
            assert!(!clusters_with(&m0, &m_back, day_a, day_a));
            assert!(!clusters_with(&m0, &m_other_sender, day_a, day_a));
            assert!(!clusters_with(&m0, &m_no_sender, day_a, day_a));
            assert!(!clusters_with(&m0, &m_out, day_a, day_a));
        }

        #[test]
        fn collapsed_monochrome_palette_preserves_sender_contrast() {
            let bg: Hsla = gpui_kit::rgb(0x555555).into();
            let secondary: Hsla = gpui_kit::rgb(0x606060).into();
            let fg: Hsla = gpui_kit::rgb(0xffffff).into();
            let collapsed: Hsla = gpui_kit::rgb(0xbbbbbb).into();
            let sig = ThemeSig {
                secondary,
                background: bg,
                foreground: fg,
                palette: [collapsed; 6],
            };

            let colors = sender_colors_for("Alice", &sig);
            let name_contrast = crate::theme::contrast_ratio(colors.name, bg);
            let body_contrast = crate::theme::contrast_ratio(fg, colors.tint);

            assert!(
                name_contrast >= 4.5,
                "collapsed monochrome theme must preserve >= 4.5:1 sender-name contrast (got {name_contrast:.3})"
            );
            assert!(
                body_contrast >= 4.5,
                "collapsed monochrome theme must preserve >= 4.5:1 body contrast (got {body_contrast:.3})"
            );
        }
    }
}
