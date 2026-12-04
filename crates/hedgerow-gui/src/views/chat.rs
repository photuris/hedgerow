//! A conversation: header, virtualized message list, context menu, and composer.

use std::cell::Cell;
use std::collections::HashMap;
#[cfg(test)]
use std::rc::Rc;
use std::time::Duration;

use chrono::NaiveDate;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, MouseButton,
    ParentElement as _, Pixels, Render, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div, list,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::model::{DeliveryStatus, Direction, Message, ThreadId};
use hedgerow_core::session::{Command, Guard};
use hedgerow_core::store::Store;

use super::composer::Composer;
use crate::app::{ChatTarget, Ui, View, should_mark_read, window_focused};
use crate::format::{self, NameColors};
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

/// Title and detail line of a thread header.
#[derive(Clone, Debug, PartialEq)]
struct Header {
    /// Channel or contact name.
    title: String,
    /// For contacts: type and route.
    detail: Option<String>,
}

/// Looks up the header of `thread` on `node` via single-row indexed queries.
fn header_for(store: &Store, node: &str, thread: &ThreadId) -> Header {
    match thread {
        ThreadId::Channel(idx) => {
            let name = store
                .channel(node, *idx)
                .unwrap_or_else(|e| {
                    tracing::warn!("read channel {idx}: {e}");
                    None
                })
                .map_or_else(|| format!("Channel {idx}"), |c| c.name);

            Header {
                title: name,
                detail: None,
            }
        }
        ThreadId::Contact(prefix) => {
            let contact = store.contact_by_prefix(node, prefix).unwrap_or_else(|e| {
                tracing::warn!("read contact {prefix}: {e}");
                None
            });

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
    /// Pre-formatted hover tooltip text.
    hover: SharedString,
    /// Cached OKLab sender label and bubble tint colors for named incoming
    /// channel messages.
    sender_colors: Option<NameColors>,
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

/// Cache key for [`Chat::rows`]: `(node, revision, limit, local_day, dark, secondary)`.
type RowsCacheKey = (Option<String>, u64, u32, NaiveDate, bool, Hsla);

/// Builds the flat virtualized row list for `messages`, pre-computing local
/// timestamps, day separators, hover titles, and per-sender OKLab colors once.
fn build_rows(
    messages: Vec<Message>,
    has_older: bool,
    is_channel: bool,
    now: i64,
    dark: bool,
    secondary: Hsla,
) -> Vec<ChatRow> {
    let mut rows = Vec::with_capacity(messages.len() + 8);

    if has_older {
        rows.push(ChatRow::LoadOlder);
    }

    let mut previous_day: Option<NaiveDate> = None;
    let mut name_palette: HashMap<String, NameColors> = HashMap::new();

    for message in messages {
        let ts = format::display_ts(&message);
        let day = format::local_date(ts);

        if previous_day != Some(day) {
            rows.push(ChatRow::Day {
                first_msg_id: message.id,
                label: SharedString::from(format::day_label(now, ts)),
            });
            previous_day = Some(day);
        }

        let clock = SharedString::from(format::clock(ts));
        let hover = SharedString::from(format::hover_title(&message));
        let outgoing = message.direction == Direction::Out;
        let sender_colors = (is_channel && !outgoing)
            .then_some(message.sender.as_deref())
            .flatten()
            .map(|name| {
                *name_palette
                    .entry(name.to_string())
                    .or_insert_with(|| format::name_colors(name, dark, secondary))
            });

        rows.push(ChatRow::Bubble(CachedBubble {
            message,
            clock,
            hover,
            sender_colors,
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
    /// Cached header keyed by `(node, revision)`.
    header_cache: Option<((Option<String>, u64), Header)>,
    /// Memoized local calendar day for the last seen `Ui::now`.
    local_day_cache: Option<(i64, NaiveDate)>,
    /// Cache key that populated `rows`.
    rows_cache_key: Option<RowsCacheKey>,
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
}

impl Chat {
    /// Creates a fresh chat view for `target`, captures and clears any one-shot
    /// [`Ui::reveal`] target, and starts the flash timer when one is present.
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

        // Never borrow `list_state` inside its scroll handler: GPUI holds
        // `list_state.0.borrow_mut()` across the callback during wheel events.
        list_state.set_scroll_handler(cx.listener(|_this, _evt, _window, cx| {
            cx.notify();
        }));

        let (initial_messages, has_older, node, revision, now) = {
            let ui_ref = ui.read(cx);
            let node = ui_ref.node.clone();
            let revision = ui_ref.revision;
            let now = ui_ref.now;
            let messages = node.as_deref().map_or_else(Vec::new, |node| {
                load_messages(&ui_ref.store, node, &target.thread, reveal, &limit)
            });
            let has_older = match (node.as_deref(), messages.first()) {
                (Some(node), Some(oldest)) => ui_ref
                    .store
                    .has_older_messages(node, &target.thread, oldest.id)
                    .unwrap_or_else(|e| {
                        tracing::warn!("check older messages: {e}");
                        false
                    }),
                _ => false,
            };

            (messages, has_older, node, revision, now)
        };
        let seen = newest_incoming(&initial_messages);
        let last_newest = initial_messages.last().map(|m| m.id);
        let local_day = format::local_date(now);
        let theme = cx.theme();
        let dark = theme.is_dark();
        let secondary = theme.secondary;
        let is_channel = matches!(target.thread, ThreadId::Channel(_));
        let rows = build_rows(
            initial_messages,
            has_older,
            is_channel,
            now,
            dark,
            secondary,
        );
        let rows_cache_key = Some((node, revision, limit.get(), local_day, dark, secondary));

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
            header_cache: None,
            local_day_cache: Some((now, local_day)),
            rows_cache_key,
            rows,
            menu: None,
            menu_focus: None,
            composer,
            _subscription: subscription,
            _flash_task: flash_task,
            #[cfg(test)]
            reveal_center_dropped: Rc::new(Cell::new(0)),
        }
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

    /// Returns the cached thread header for `(node, revision)`, refreshing from
    /// SQLite only on cache miss.
    fn cached_header(&mut self, cx: &App) -> Header {
        let ui = self.ui.read(cx);
        let key = (ui.node.clone(), ui.revision);

        if let Some((cached_key, header)) = &self.header_cache
            && *cached_key == key
        {
            return header.clone();
        }

        let header = ui.node.as_deref().map_or_else(
            || Header {
                title: String::new(),
                detail: None,
            },
            |node| header_for(&ui.store, node, &self.target.thread),
        );

        self.header_cache = Some((key, header.clone()));

        header
    }

    /// Refreshes [`Self::rows`] and updates [`Self::list_state`] when
    /// `(node, revision, limit, local_day, dark, secondary)` changed. Frames
    /// that hit the cache perform zero SQLite queries, zero OKLab calculations,
    /// and zero `chrono::Local` conversions.
    fn sync_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (node, revision, now) = {
            let ui = self.ui.read(cx);

            (ui.node.clone(), ui.revision, ui.now)
        };
        let local_day = self.local_day(now);
        let theme = cx.theme();
        let dark = theme.is_dark();
        let secondary = theme.secondary;
        let cache_key: RowsCacheKey = (
            node.clone(),
            revision,
            self.limit.get(),
            local_day,
            dark,
            secondary,
        );

        if self.rows_cache_key.as_ref() == Some(&cache_key) {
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

        let (messages, has_older) = {
            let ui = self.ui.read(cx);
            let messages = node.as_deref().map_or_else(Vec::new, |node| {
                load_messages(
                    &ui.store,
                    node,
                    &self.target.thread,
                    self.reveal,
                    &self.limit,
                )
            });
            let has_older = match (node.as_deref(), messages.first()) {
                (Some(node), Some(oldest)) => ui
                    .store
                    .has_older_messages(node, &self.target.thread, oldest.id)
                    .unwrap_or_else(|e| {
                        tracing::warn!("check older messages: {e}");
                        false
                    }),
                _ => false,
            };

            (messages, has_older)
        };

        let latest_in = newest_incoming(&messages);

        if latest_in != self.seen {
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

        let mut new_in_count: usize = 0;
        let mut has_new_out = false;

        if !self.opening {
            match self.last_newest {
                Some(prev_max) => {
                    for message in messages.iter().rev().take_while(|m| m.id > prev_max) {
                        match message.direction {
                            Direction::Out => has_new_out = true,
                            Direction::In => new_in_count += 1,
                        }
                    }
                }
                None => {
                    for message in &messages {
                        match message.direction {
                            Direction::Out => has_new_out = true,
                            Direction::In => new_in_count += 1,
                        }
                    }
                }
            }
        }

        let is_channel = matches!(self.target.thread, ThreadId::Channel(_));
        let new_rows = build_rows(messages, has_older, is_channel, now, dark, secondary);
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
        self.rows_cache_key = Some((node, revision, self.limit.get(), local_day, dark, secondary));

        if !self.opening {
            self.last_newest = newest_message_id(&self.rows);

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
                .pt(px(10.))
                .pb(px(4.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(10.))
                        .py(px(1.))
                        .rounded(px(10.))
                        .text_size(views::TEXT_CAPTION)
                        .text_color(muted)
                        .bg(secondary)
                        .child(views::text(label.clone())),
                )
                .into_any_element(),
            ChatRow::Bubble(cached) => {
                let is_channel = matches!(self.target.thread, ThreadId::Channel(_));

                div()
                    .w_full()
                    .px(views::GUTTER)
                    .py(px(4.))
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
            menu_button("msg-copy", "Copy message")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ui.update(cx, |ui, cx| ui.copy(&copy_text, cx));
                    this.close_menu(window, cx);
                }))
                .into_any_element(),
        );

        if let Some(sender) = menu.mention_sender {
            let label = format!("Mention @{sender}");

            items.push(
                menu_button("msg-mention", label)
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
                menu_button("msg-retry", "Retry")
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

        let header = self.cached_header(cx);

        self.sync_rows(window, cx);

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

        if !scrolled_up {
            self.unseen_below = 0;
        }

        let unseen_below = self.unseen_below;
        let show_jump = scrolled_up || unseen_below > 0;
        let empty = self.rows.is_empty();
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let Header { title, detail } = header;
        let ui_unread = self.ui.clone();
        let unread_thread = self.target.thread.clone();
        let chat_rows = cx.entity().clone();
        let menu = self.render_menu(cx);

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
                                .text_color(muted)
                                .child(views::text("No messages yet")),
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

/// A left-aligned menu item button whose visible text is recorded for UI tests.
fn menu_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    let label: SharedString = label.into();

    Button::new(id)
        .ghost()
        .small()
        .w_full()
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
    /// Shared application state for retrying failed sends.
    ui: Entity<Ui>,
    /// Parent chat entity for opening the bubble right-click menu.
    chat: Entity<Chat>,
    /// Pre-computed message data, timestamps, hover text, and sender colors.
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
            hover,
            sender_colors,
        } = cached;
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
        let id = message.id;
        let row_id = u64::try_from(id).unwrap_or(0);
        let menu_text = message.text.clone();
        let can_retry = outgoing && failed;
        let theme = cx.theme();
        let secondary = theme.secondary;
        let primary = theme.primary;
        let primary_fg = theme.primary_foreground;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let (bubble_bg, bubble_fg) = if outgoing {
            (primary, primary_fg)
        } else if let Some(colors) = sender_colors {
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
            })
            .when_some(sender.zip(sender_colors), |d, (sender, colors)| {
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
                                .id(("msg-status", row_id))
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
}
