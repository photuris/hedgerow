//! Root shell view, shared [`Ui`] state entity, GPUI actions, and boot
//! configuration shared with `main`.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render, Styled as _,
    Subscription, Task, TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    base::ResizeHandleState,
    component::{
        ActiveTheme as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        resizable::{ResizableState, h_resizable, resizable_panel},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::config::Config;
use hedgerow_core::model::{
    Channel, Contact, DeviceInfo, Message, NotifyMode, StoreRevisionsSnapshot, ThreadId,
    ThreadSummary,
};
use hedgerow_core::radio::FakeRadio;
use hedgerow_core::session::{Command, ConnState, Connector, Guard, Session, Update};
use hedgerow_core::store::Store;
use hedgerow_core::text;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::mpsc::unbounded_channel;

use crate::format;
use crate::notifier;
use crate::theme::{self, Theme, Watcher};
use crate::views::{
    self,
    chat::Chat,
    contacts::{Contacts, ExportDialog},
    layers::LayerStack,
    palette::Palette,
    search::Search,
    settings::Settings,
    sidebar::Sidebar,
    toast::StatusTone,
};

/// How long a toast stays up.
const TOAST_SECS: u64 = 4;

/// How often relative times are recomputed.
const CLOCK_TICK_SECS: u64 = 30;

/// Narrowest sidebar the divider allows, in pixels.
const SIDEBAR_MIN: u32 = 180;

/// Widest sidebar the divider allows, in pixels.
const SIDEBAR_MAX: u32 = 480;

/// Narrowest main pane, in pixels, before the sidebar folds away.
const MAIN_MIN: u32 = 360;

/// Fewest characters of a search that show results.
pub const MIN_SEARCH_CHARS: usize = 2;

/// Maximum number of conversations retained in [`Ui`]'s bounded chat LRU cache.
const CHAT_CACHE_CAPACITY: usize = 8;

gpui_kit::actions!(
    hedgerow,
    [
        /// Show or hide the sidebar.
        ToggleSidebar,
        /// Open the sidebar and focus the search box.
        FocusSearch,
        /// Open Settings.
        OpenSettings,
        /// Open the command palette.
        OpenPalette,
        /// Close the topmost layer or view.
        Close,
        /// Select the next visible conversation in sidebar order.
        NextThread,
        /// Select the previous visible conversation in sidebar order.
        PrevThread,
        /// Select the next visible conversation with unread messages.
        NextUnreadThread,
        /// Select the previous visible conversation with unread messages.
        PrevUnreadThread,
        /// Select the 1st visible conversation in sidebar order.
        SelectThread1,
        /// Select the 2nd visible conversation in sidebar order.
        SelectThread2,
        /// Select the 3rd visible conversation in sidebar order.
        SelectThread3,
        /// Select the 4th visible conversation in sidebar order.
        SelectThread4,
        /// Select the 5th visible conversation in sidebar order.
        SelectThread5,
        /// Select the 6th visible conversation in sidebar order.
        SelectThread6,
        /// Select the 7th visible conversation in sidebar order.
        SelectThread7,
        /// Select the 8th visible conversation in sidebar order.
        SelectThread8,
        /// Select the 9th visible conversation in sidebar order.
        SelectThread9,
    ]
);

/// Global shortcut bindings for the application shell.
///
/// Uses `cmd-` on macOS and `ctrl-` on other platforms so the bindings resolve
/// statically without requiring an `App` handle.
pub fn key_bindings() -> Vec<KeyBinding> {
    let toggle = if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-b"
    };
    let search = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    let settings = if cfg!(target_os = "macos") {
        "cmd-,"
    } else {
        "ctrl-,"
    };
    let palette = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    let global = Some("(Shell || (Shell > Input)) && !Modal");
    let digits: [&'static str; 9] = if cfg!(target_os = "macos") {
        [
            "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
        ]
    } else {
        [
            "ctrl-1", "ctrl-2", "ctrl-3", "ctrl-4", "ctrl-5", "ctrl-6", "ctrl-7", "ctrl-8",
            "ctrl-9",
        ]
    };

    vec![
        KeyBinding::new(
            toggle,
            ToggleSidebar,
            Some("Shell && !Input && !Main && !Modal"),
        ),
        KeyBinding::new(search, FocusSearch, global),
        KeyBinding::new(settings, OpenSettings, global),
        KeyBinding::new("escape", Close, Some("Shell || (Shell > Input)")),
        KeyBinding::new("alt-down", NextThread, global),
        KeyBinding::new("alt-up", PrevThread, global),
        KeyBinding::new("alt-shift-down", NextUnreadThread, global),
        KeyBinding::new("alt-shift-up", PrevUnreadThread, global),
        KeyBinding::new(digits[0], SelectThread1, global),
        KeyBinding::new(digits[1], SelectThread2, global),
        KeyBinding::new(digits[2], SelectThread3, global),
        KeyBinding::new(digits[3], SelectThread4, global),
        KeyBinding::new(digits[4], SelectThread5, global),
        KeyBinding::new(digits[5], SelectThread6, global),
        KeyBinding::new(digits[6], SelectThread7, global),
        KeyBinding::new(digits[7], SelectThread8, global),
        KeyBinding::new(digits[8], SelectThread9, global),
        KeyBinding::new(palette, OpenPalette, global),
    ]
}

/// The test hooks, read from the environment once in `main`.
#[derive(Clone, Default)]
pub struct Hooks {
    /// `HEDGEROW_EXIT_AFTER_MS`: exit after this many milliseconds.
    pub exit_after_ms: Option<u64>,
    /// `HEDGEROW_START_VIEW`: the initial view, see [`View::parse_start`].
    pub start_view: Option<String>,
}

/// Everything `main` hands to [`Shell::new`].
#[derive(Clone)]
pub struct Boot {
    /// The message store.
    pub store: Store,
    /// The loaded (or default) configuration.
    pub config: Config,
    /// The demo radio in UI-test mode; `None` connects a real radio.
    pub fake: Option<FakeRadio>,
    /// The test hooks.
    pub hooks: Hooks,
    /// Multi-thread tokio runtime handle for radio session tasks.
    pub runtime: tokio::runtime::Handle,
    /// The Omarchy colors file to read and watch; `None` only in tests.
    pub theme: Option<PathBuf>,
}

/// A tab of the settings view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    /// Transport and target.
    Connection,
    /// Device name, radio, and power.
    Device,
    /// Channel slots.
    Channels,
}

/// What the main region shows.
#[derive(Clone, Debug, PartialEq)]
pub enum View {
    /// Nothing selected.
    None,
    /// One conversation.
    Thread(ThreadId),
    /// The contact list.
    Contacts,
    /// The settings.
    Settings(SettingsTab),
    /// Message search results for this query, as typed.
    Search(String),
}

impl View {
    /// Parses `HEDGEROW_START_VIEW`: `contacts`,
    /// `settings:connection|device|channels`, `thread:channel:<idx>`, or
    /// `thread:contact:<prefix>`. Anything else is `None`.
    pub fn parse_start(s: &str) -> Option<View> {
        match s {
            "contacts" => return Some(View::Contacts),
            "settings:connection" => return Some(View::Settings(SettingsTab::Connection)),
            "settings:device" => return Some(View::Settings(SettingsTab::Device)),
            "settings:channels" => return Some(View::Settings(SettingsTab::Channels)),
            _ => {}
        }

        let (kind, key) = s.strip_prefix("thread:")?.split_once(':')?;

        if key.is_empty() {
            return None;
        }

        ThreadId::from_parts(kind, key).map(View::Thread)
    }
}

/// Keeps a sidebar width within the limits the divider allows.
pub fn clamp_sidebar(width: u32) -> u32 {
    width.clamp(SIDEBAR_MIN, SIDEBAR_MAX)
}

/// `config` with the sidebar `width`, or `None` when it already has it.
fn with_sidebar_width(config: &Config, width: u32) -> Option<Config> {
    if config.ui.sidebar_width == width {
        return None;
    }

    let mut updated = config.clone();

    updated.ui.sidebar_width = width;

    Some(updated)
}

/// What a global key chord asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortcut {
    /// Show or hide the sidebar.
    ToggleSidebar,
    /// Open the sidebar and focus the search box.
    FocusSearch,
    /// Open the settings, unless they are already showing.
    OpenSettings,
}

/// The window title: `Hedgerow`, or `(N) Hedgerow` with unread messages.
pub fn window_title(unread: u32) -> String {
    if unread == 0 {
        "Hedgerow".to_string()
    } else {
        format!("({unread}) Hedgerow")
    }
}

/// Returns every thread visible in the sidebar's main lists in exact sidebar
/// order: all channel threads first, followed by non-archived contact threads.
pub fn visible_threads(threads: &[ThreadSummary]) -> Vec<&ThreadSummary> {
    let mut visible: Vec<&ThreadSummary> = threads
        .iter()
        .filter(|t| matches!(t.thread, ThreadId::Channel(_)))
        .collect();

    visible.extend(
        threads
            .iter()
            .filter(|t| matches!(t.thread, ThreadId::Contact(_)) && !t.archived),
    );

    visible
}

/// Steps from `current` through [`visible_threads`] forward or backward,
/// wrapping around. When `unread_only` is `true`, returns the first visible
/// thread with `unread > 0` encountered from the next position (or `None` when
/// none is unread).
pub fn step_thread(
    threads: &[ThreadSummary],
    current: Option<&ThreadId>,
    forward: bool,
    unread_only: bool,
) -> Option<ThreadId> {
    let visible = visible_threads(threads);
    let len = visible.len();

    if len == 0 {
        return None;
    }

    let pos = current.and_then(|cur| visible.iter().position(|t| &t.thread == cur));
    let start = match (pos, forward) {
        (Some(i), true) => (i + 1) % len,
        (Some(i), false) => (i + len - 1) % len,
        (None, true) => 0,
        (None, false) => len - 1,
    };

    if !unread_only {
        return Some(visible[start].thread.clone());
    }

    for offset in 0..len {
        let idx = if forward {
            (start + offset) % len
        } else {
            (start + len - offset) % len
        };

        if visible[idx].unread > 0 {
            return Some(visible[idx].thread.clone());
        }
    }

    None
}

/// Returns the `index`-th thread in [`visible_threads`], or `None` when out of
/// bounds.
pub fn nth_thread(threads: &[ThreadSummary], index: usize) -> Option<ThreadId> {
    visible_threads(threads)
        .get(index)
        .map(|t| t.thread.clone())
}

/// The node whose data the views show: the connected device, else the one
/// seen last.
pub fn node_for(state: &ConnState, store: &Store) -> Option<String> {
    if let ConnState::Connected(device) = state {
        return Some(device.node_id.clone());
    }

    store.last_node().unwrap_or_else(|e| {
        tracing::warn!("read last node: {e}");
        None
    })
}

/// The node id of the radio `state` is connected to.
pub fn connected_node(state: &ConnState) -> Option<String> {
    match state {
        ConnState::Connected(device) => Some(device.node_id.clone()),
        _ => None,
    }
}

/// What a mounted chat belongs to: its node and, for a channel thread, the
/// secret of the slot's occupant when the chat was opened.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatTarget {
    /// The open thread.
    pub(crate) thread: ThreadId,
    /// The node whose data the chat shows.
    pub(crate) node: Option<String>,
    /// The secret held by the thread's channel slot; `None` for a contact
    /// thread or an empty slot.
    pub(crate) secret: Option<[u8; 16]>,
}

impl ChatTarget {
    /// Reads the target of `thread` on `node` from the store.
    pub(crate) fn of(store: &Store, node: Option<String>, thread: ThreadId) -> ChatTarget {
        let channels = match (&thread, &node) {
            (ThreadId::Channel(_), Some(node)) => store.channels(node).unwrap_or_default(),
            _ => Vec::new(),
        };

        ChatTarget::in_channels(&channels, node, thread)
    }

    /// The target of `thread` on `node` given the node's stored `channels`.
    pub(crate) fn in_channels(
        channels: &[Channel],
        node: Option<String>,
        thread: ThreadId,
    ) -> ChatTarget {
        let secret = match &thread {
            ThreadId::Channel(idx) => channels.iter().find(|c| c.idx == *idx).map(|c| c.secret),
            ThreadId::Contact(_) => None,
        };

        ChatTarget {
            thread,
            node,
            secret,
        }
    }

    /// The key that remounts the chat when the node, the thread, or the
    /// channel in the thread's slot changes.
    pub(crate) fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.node.as_deref().unwrap_or_default(),
            self.thread.kind(),
            self.thread.key(),
            self.secret.map(|s| text::to_hex(&s)).unwrap_or_default(),
        )
    }
}

/// Whether the open thread should be marked read again: only when its newest
/// incoming message id grew and the window has focus.
pub fn should_mark_read(previous: Option<i64>, newest: Option<i64>, focused: bool) -> bool {
    focused && newest > previous
}

#[cfg(test)]
thread_local! {
    /// What [`window_focused`] reports in tests.
    static TEST_FOCUS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(not(test))]
thread_local! {
    /// Whether the window is active, updated from `cx.observe_window_activation`.
    static WINDOW_FOCUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Sets what [`window_focused`] reports in this test's thread.
#[cfg(test)]
pub fn set_test_focus(focused: bool) {
    TEST_FOCUS.with(|cell| cell.set(focused));
}

/// Records the window's active state on the UI thread.
fn set_window_focused(focused: bool) {
    #[cfg(not(test))]
    WINDOW_FOCUSED.with(|cell| cell.set(focused));

    #[cfg(test)]
    let _ = focused;
}

/// Whether the window has focus. Tests report a focused window unless
/// [`set_test_focus`] says otherwise.
pub fn window_focused() -> bool {
    #[cfg(test)]
    {
        TEST_FOCUS.with(std::cell::Cell::get)
    }

    #[cfg(not(test))]
    {
        WINDOW_FOCUSED.with(std::cell::Cell::get)
    }
}

/// Current unix time in seconds.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Cached header metadata for a conversation view.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "shared chat cache header metadata for thread switch reuse"
)]
pub(crate) struct ChatCacheHeader {
    /// Conversation title.
    pub title: String,
    /// Optional subtitle or channel metadata line.
    pub detail: Option<String>,
    /// Channel slot index when the thread is a channel.
    pub channel_slot: Option<u8>,
    /// Channel kind label when the thread is a channel.
    pub channel_kind: Option<&'static str>,
}

/// Cached message window and domain revision watermarks for one conversation.
#[derive(Clone, Debug, PartialEq)]
#[allow(
    dead_code,
    reason = "shared chat cache entry for bounded thread switch reuse"
)]
pub(crate) struct ChatCacheEntry {
    /// Cached messages in display order.
    pub messages: Arc<Vec<Message>>,
    /// Whether older messages exist before `messages`.
    pub has_older: bool,
    /// Store `message_inserts` revision when this entry was populated.
    pub message_inserts_rev: u64,
    /// Store `message_statuses` revision when this entry was populated.
    pub message_statuses_rev: u64,
    /// Store `channels` revision when this entry was populated.
    pub channels_rev: u64,
    /// Message limit used to populate this entry.
    pub limit: u32,
    /// Cached header paired with its domain revision (`channels_rev` or `contacts_rev`).
    pub header: Option<(ChatCacheHeader, u64)>,
}

/// Coalesced batch of session broadcast updates drained in a single wake.
#[derive(Default)]
struct UpdateBatch {
    /// Latest connection state received, if not superseded by a lag resync.
    state: Option<ConnState>,
    /// Whether a broadcast lag occurred and the authoritative session state must be read.
    sync_state: bool,
    /// Whether at least one store mutation notification arrived.
    store_changed: bool,
    /// Latest informational notice text to show in a toast.
    notice: Option<String>,
    /// Latest exported contact card URI.
    exported: Option<String>,
}

impl UpdateBatch {
    /// Folds one broadcast result into the batch; returns `false` when the
    /// channel is closed.
    fn push(&mut self, item: Result<Update, RecvError>) -> bool {
        match item {
            Ok(Update::State(state)) => {
                if !self.sync_state {
                    self.state = Some(state);
                }
                true
            }
            Ok(Update::StoreChanged) => {
                self.store_changed = true;
                true
            }
            Ok(Update::Received { .. }) => true,
            Ok(Update::Notice(text)) => {
                self.notice = Some(text);
                true
            }
            Ok(Update::Exported(uri)) => {
                self.exported = Some(uri);
                true
            }
            Err(RecvError::Lagged(_)) => {
                self.sync_state = true;
                self.state = None;
                self.store_changed = true;
                true
            }
            Err(RecvError::Closed) => false,
        }
    }

    /// Whether this batch contains any UI-visible update.
    fn is_empty(&self) -> bool {
        self.state.is_none()
            && !self.sync_state
            && !self.store_changed
            && self.notice.is_none()
            && self.exported.is_none()
    }
}

/// Drains `first` and any immediately buffered broadcast messages into one
/// [`UpdateBatch`], returning `(batch, closed)`.
fn drain_update_batch(
    updates: &mut tokio::sync::broadcast::Receiver<Update>,
    first: Result<Update, RecvError>,
) -> (UpdateBatch, bool) {
    let mut batch = UpdateBatch::default();
    let mut closed = !batch.push(first);

    if !closed {
        loop {
            match updates.try_recv() {
                Ok(update) => {
                    batch.push(Ok(update));
                }
                Err(TryRecvError::Lagged(n)) => {
                    batch.push(Err(RecvError::Lagged(n)));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Closed) => {
                    closed = true;
                    break;
                }
            }
        }
    }

    (batch, closed)
}

/// Revision-keyed read snapshot of the store for render paths.
#[derive(Default)]
struct StoreCache {
    /// `(node, revision)` that populated the snapshot; `None` before the first
    /// read.
    key: Option<(Option<String>, u64)>,
    /// Thread summaries for `key`.
    threads: Arc<Vec<ThreadSummary>>,
    /// Stored channels for `key`.
    channels: Arc<Vec<Channel>>,
    /// Last stored device report for `key`.
    stored_device: Option<DeviceInfo>,
    /// Total unread incoming messages for `key`.
    unread_total: u32,
    /// Lazily loaded contacts for `key`, cleared whenever `key` changes.
    contacts: Option<Arc<Vec<Contact>>>,
    /// Number of times the core snapshot has refreshed from SQLite.
    refreshes: u64,
}

/// One-shot post-snapshot pause gate used by UI tests to freeze a background
/// search after `Store::search_snapshot` returns and before it delivers to
/// [`Search`].
#[cfg(test)]
pub(crate) struct TestSearchGate {
    /// Signalled immediately after `Store::search_snapshot` completes.
    pub(crate) captured_tx: std::sync::mpsc::SyncSender<()>,
    /// Blocks the background search worker until released by the test.
    pub(crate) release_rx: std::sync::mpsc::Receiver<()>,
}

/// Test-side handle for [`TestSearchGate`]; releases the worker on [`Drop`] so
/// a failing assertion never deadlocks the background thread.
#[cfg(test)]
pub(crate) struct TestSearchGateHandle {
    /// Receives the post-snapshot signal from the background worker.
    captured_rx: std::sync::mpsc::Receiver<()>,
    /// Releases the paused worker when sent or dropped.
    release_tx: Option<std::sync::mpsc::SyncSender<()>>,
}

#[cfg(test)]
impl TestSearchGateHandle {
    /// Waits until the gated background search has finished reading its
    /// SQLite snapshot and is paused before delivery.
    pub(crate) fn wait_captured(&self) {
        self.captured_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("background search did not capture snapshot in time");
    }

    /// Releases the paused background search to return its frozen snapshot.
    pub(crate) fn release(mut self) {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
impl Drop for TestSearchGateHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Shared state held in one `Entity<Ui>` per window.
pub struct Ui {
    /// The message store.
    pub store: Store,
    /// The session actor.
    pub session: Session,
    /// Multi-thread tokio runtime handle for background radio operations.
    pub runtime: tokio::runtime::Handle,
    /// The configuration in force; the connection settings edit it.
    pub config: Config,
    /// Whether the app runs on the demo radio (UI-test mode).
    pub ui_test: bool,
    /// Connection state, from session updates.
    pub state: ConnState,
    /// The node whose data is shown.
    pub node: Option<String>,
    /// Bumped whenever stored data may have changed; views re-read on it.
    pub revision: u64,
    /// What the main region shows.
    pub view: View,
    /// The toast text, if any.
    pub toast: Option<String>,
    /// Visual outcome severity of the active toast.
    pub toast_tone: StatusTone,
    /// Whether the command palette overlay is open.
    pub palette_open: bool,
    /// Monotonic generation incremented on every command palette open so
    /// deferred callbacks and clicks from earlier openings are rejected.
    pub(crate) palette_gen: u64,
    /// Current time, refreshed every [`CLOCK_TICK_SECS`].
    pub now: i64,
    /// The contact card to show in the export dialog, if any.
    pub exported: Option<String>,
    /// Whether the sidebar is shown. Not saved.
    pub sidebar_open: bool,
    /// Sidebar width in pixels, always within the divider's limits.
    pub sidebar_width: u32,
    /// Whether the window is too narrow for the sidebar and [`MAIN_MIN`].
    narrow: bool,
    /// Whether narrowing the window hid the sidebar, so widening it again
    /// brings the sidebar back. Showing or hiding it by hand clears this.
    folded: bool,
    /// The text in the sidebar's search box.
    pub search: String,
    /// Set to ask the sidebar's search box to take focus; the box clears it.
    pub focus_search: bool,
    /// The message the open chat should scroll to and flash, once.
    pub reveal: Option<i64>,
    /// Set when a notification click asks the shell to activate the window.
    pub raise_window: bool,
    /// Identifies the latest toast, so an old timer does not clear a new one.
    toast_seq: u64,
    /// The (thread, node) pair last marked read by opening it.
    opened: Option<(ThreadId, String)>,
    /// The view a search replaced, which clearing the search brings back.
    before_search: Option<View>,
    /// The view the settings replaced, which closing them brings back.
    before_settings: Option<View>,
    /// Revision-keyed cache for render-time store reads.
    cache: RefCell<StoreCache>,
    /// Bounded LRU cache of recently opened chat histories keyed by [`ChatTarget::key`].
    chat_cache: RefCell<VecDeque<(String, ChatCacheEntry)>>,
    /// Per-thread composer drafts keyed by [`ChatTarget::key`].
    drafts: HashMap<String, String>,
    /// Instance-scoped one-shot gate for deterministic async search tests.
    #[cfg(test)]
    search_gate: RefCell<Option<TestSearchGate>>,
    /// Foreground task draining session broadcast updates.
    updates_task: Option<Task<()>>,
    /// Timer task clearing the active toast after [`TOAST_SECS`].
    toast_task: Option<Task<()>>,
}

impl Ui {
    /// Spawns the session inside `boot.runtime` and builds the initial state.
    fn new(boot: &Boot) -> Ui {
        let connector = match &boot.fake {
            Some(radio) => Connector::Fake(radio.clone()),
            None => Connector::Real,
        };
        let session = {
            let _guard = boot.runtime.enter();

            Session::spawn(
                boot.store.clone(),
                boot.config.connection.clone(),
                connector,
            )
        };
        let state = session.state();
        let node = node_for(&state, &boot.store);
        let view = boot
            .hooks
            .start_view
            .as_deref()
            .and_then(View::parse_start)
            .unwrap_or(View::None);

        Ui {
            store: boot.store.clone(),
            session,
            runtime: boot.runtime.clone(),
            config: boot.config.clone(),
            ui_test: boot.fake.is_some(),
            state,
            node,
            revision: 0,
            view,
            toast: None,
            toast_tone: StatusTone::Info,
            palette_open: false,
            palette_gen: 0,
            now: now_secs(),
            exported: None,
            sidebar_open: true,
            sidebar_width: clamp_sidebar(boot.config.ui.sidebar_width),
            narrow: false,
            folded: false,
            search: String::new(),
            focus_search: false,
            reveal: None,
            raise_window: false,
            toast_seq: 0,
            opened: None,
            before_search: None,
            before_settings: None,
            cache: RefCell::new(StoreCache::default()),
            chat_cache: RefCell::new(VecDeque::with_capacity(CHAT_CACHE_CAPACITY)),
            drafts: HashMap::new(),
            #[cfg(test)]
            search_gate: RefCell::new(None),
            updates_task: None,
            toast_task: None,
        }
    }

    /// Populates the revision-keyed store cache from a single consistent
    /// [`Store::snapshot`] read if `(self.node, self.revision)` differs from
    /// the cached key.
    fn ensure_cache(&self) {
        let want = (self.node.clone(), self.revision);

        if self.cache.borrow().key.as_ref() == Some(&want) {
            return;
        }

        let (threads, channels, stored_device, unread_total, queried) = match &self.node {
            Some(node) => match self.store.snapshot(node) {
                Ok(snap) => (
                    Arc::new(snap.threads),
                    Arc::new(snap.channels),
                    snap.device,
                    snap.unread_total,
                    true,
                ),
                Err(e) => {
                    tracing::warn!("store snapshot: {e}");
                    (Arc::new(Vec::new()), Arc::new(Vec::new()), None, 0, true)
                }
            },
            None => (Arc::new(Vec::new()), Arc::new(Vec::new()), None, 0, false),
        };

        let mut cache = self.cache.borrow_mut();

        cache.key = Some(want);
        cache.threads = threads;
        cache.channels = channels;
        cache.stored_device = stored_device;
        cache.unread_total = unread_total;
        cache.contacts = None;

        if queried {
            cache.refreshes += 1;
        }
    }

    /// Current per-domain monotonic revision snapshot from the underlying store.
    #[allow(
        dead_code,
        reason = "domain revision snapshot accessor for pane caches"
    )]
    pub fn store_revisions(&self) -> StoreRevisionsSnapshot {
        self.store.revisions()
    }

    /// Cached thread summaries for the current `(node, revision)`.
    pub fn cached_threads(&self) -> Arc<Vec<ThreadSummary>> {
        self.ensure_cache();
        Arc::clone(&self.cache.borrow().threads)
    }

    /// Cached channel slots for the current `(node, revision)`.
    pub fn cached_channels(&self) -> Arc<Vec<Channel>> {
        self.ensure_cache();
        Arc::clone(&self.cache.borrow().channels)
    }

    /// Live device report when connected, otherwise the cached stored device
    /// for the current `(node, revision)`.
    pub fn cached_device(&self) -> Option<DeviceInfo> {
        if let ConnState::Connected(device) = &self.state {
            return Some(device.clone());
        }

        self.ensure_cache();
        self.cache.borrow().stored_device.clone()
    }

    /// Cached unread message total for the current `(node, revision)`.
    pub fn cached_unread_total(&self) -> u32 {
        self.ensure_cache();
        self.cache.borrow().unread_total
    }

    /// Lazily cached contacts for the current `(node, revision)`.
    pub fn cached_contacts(&self) -> Arc<Vec<Contact>> {
        self.ensure_cache();

        if let Some(contacts) = self.cache.borrow().contacts.as_ref() {
            return Arc::clone(contacts);
        }

        let contacts = match &self.node {
            Some(node) => Arc::new(self.store.contacts(node).unwrap_or_else(|e| {
                tracing::warn!("list contacts: {e}");
                Vec::new()
            })),
            None => Arc::new(Vec::new()),
        };

        self.cache.borrow_mut().contacts = Some(Arc::clone(&contacts));

        contacts
    }

    /// Resolves [`ChatTarget`] for `thread` against the cached channels for the
    /// current `(node, revision)`.
    pub(crate) fn cached_chat_target(&self, thread: ThreadId) -> ChatTarget {
        ChatTarget::in_channels(&self.cached_channels(), self.node.clone(), thread)
    }

    /// Returns the cached chat entry for `key`, promoting hits to the MRU front.
    #[allow(dead_code, reason = "bounded chat LRU lookup for thread switch reuse")]
    pub(crate) fn cached_chat(&self, key: &str) -> Option<ChatCacheEntry> {
        let mut cache = self.chat_cache.borrow_mut();
        let pos = cache.iter().position(|(k, _)| k == key)?;
        let (k, entry) = cache.remove(pos)?;
        let out = entry.clone();

        cache.push_front((k, entry));

        Some(out)
    }

    /// Inserts or updates the cached chat entry for `key` at the MRU front,
    /// evicting the least-recently-used entry when capacity exceeds
    /// [`CHAT_CACHE_CAPACITY`].
    #[allow(dead_code, reason = "bounded chat LRU insert for thread switch reuse")]
    pub(crate) fn put_chat(&self, key: String, entry: ChatCacheEntry) {
        let mut cache = self.chat_cache.borrow_mut();

        if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
            cache.remove(pos);
        }

        cache.push_front((key, entry));

        while cache.len() > CHAT_CACHE_CAPACITY {
            cache.pop_back();
        }
    }

    /// Returns the saved composer draft for `key`, or an empty string if none.
    pub(crate) fn draft(&self, key: &str) -> String {
        self.drafts.get(key).cloned().unwrap_or_default()
    }

    /// Saves `text` as the composer draft for `key`, removing the entry when
    /// empty. Does not notify observers so typing never triggers shell renders.
    pub(crate) fn set_draft(&mut self, key: String, text: String) {
        if text.is_empty() {
            self.drafts.remove(&key);
        } else {
            self.drafts.insert(key, text);
        }
    }

    /// Removes any saved composer draft for `key`.
    pub(crate) fn clear_draft(&mut self, key: &str) {
        self.drafts.remove(key);
    }

    /// Number of times the core [`StoreCache`] snapshot has refreshed from
    /// SQLite.
    #[cfg(test)]
    pub fn cache_refreshes(&self) -> u64 {
        self.cache.borrow().refreshes
    }

    /// Arms a one-shot post-snapshot pause gate on this [`Ui`] instance for
    /// the next background search spawned by [`Search`].
    #[cfg(test)]
    pub(crate) fn arm_search_gate(&self) -> TestSearchGateHandle {
        let (captured_tx, captured_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);

        *self.search_gate.borrow_mut() = Some(TestSearchGate {
            captured_tx,
            release_rx,
        });

        TestSearchGateHandle {
            captured_rx,
            release_tx: Some(release_tx),
        }
    }

    /// Consumes the armed [`TestSearchGate`], if any, so only one background
    /// search pauses at it.
    #[cfg(test)]
    pub(crate) fn take_search_gate(&self) -> Option<TestSearchGate> {
        self.search_gate.borrow_mut().take()
    }

    /// Tells every view that stored data may have changed.
    pub fn bump(&mut self, cx: &mut Context<Ui>) {
        self.revision += 1;
        cx.notify();
    }

    /// Arms `text` with `tone` for [`TOAST_SECS`] without notifying observers.
    fn arm_toast(&mut self, text: String, tone: StatusTone, cx: &mut Context<Ui>) {
        self.toast_seq += 1;
        let id = self.toast_seq;

        self.toast = Some(text);
        self.toast_tone = tone;

        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(TOAST_SECS))
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.toast_seq == id {
                    this.toast = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Shows `text` with visual severity `tone` for [`TOAST_SECS`].
    pub fn show_toast_toned(&mut self, text: String, tone: StatusTone, cx: &mut Context<Ui>) {
        self.arm_toast(text, tone, cx);
        cx.notify();
    }

    /// Shows `text` with [`StatusTone::Info`] for [`TOAST_SECS`].
    pub fn show_toast(&mut self, text: String, cx: &mut Context<Ui>) {
        self.show_toast_toned(text, StatusTone::Info, cx);
    }

    /// Opens the command palette and advances its opening generation.
    pub fn open_palette(&mut self, cx: &mut Context<Ui>) {
        self.palette_open = true;
        self.palette_gen = self.palette_gen.wrapping_add(1);
        cx.notify();
    }

    /// Closes the command palette.
    pub fn close_palette(&mut self, cx: &mut Context<Ui>) {
        if self.palette_open {
            self.palette_open = false;
            cx.notify();
        }
    }

    /// Tells the user that a confirmed action was dropped because the radio
    /// it was meant for is gone or its state no longer matches.
    pub fn show_cancelled(&mut self, cx: &mut Context<Ui>) {
        self.show_toast_toned(
            "The radio changed; action cancelled".to_string(),
            StatusTone::Warning,
            cx,
        );
    }

    /// Puts `text` on the system clipboard and announces it in a toast.
    pub fn copy(&mut self, text: &str, cx: &mut Context<Ui>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        self.show_toast_toned("Copied".to_string(), StatusTone::Success, cx);
    }

    /// Logs a failed store write and tells the user.
    pub(crate) fn report(
        &mut self,
        what: &str,
        error: &hedgerow_core::Error,
        cx: &mut Context<Ui>,
    ) {
        tracing::warn!("{what}: {error}");
        self.show_toast_toned(format!("{what}: {error}"), StatusTone::Error, cx);
    }

    /// Takes the state from the session (the authority) and recomputes the node.
    fn sync_state(&mut self, cx: &mut Context<Ui>) {
        self.apply_state(self.session.state(), cx);
    }

    /// Stores `state` and recomputes the node.
    pub(crate) fn apply_state(&mut self, state: ConnState, cx: &mut Context<Ui>) {
        self.node = node_for(&state, &self.store);
        self.state = state;
        cx.notify();
    }

    /// Applies one coalesced [`UpdateBatch`] with a single `cx.notify()`.
    fn apply_update_batch(&mut self, batch: UpdateBatch, cx: &mut Context<Ui>) {
        if batch.sync_state {
            let state = self.session.state();

            self.node = node_for(&state, &self.store);
            self.state = state;
        } else if let Some(state) = batch.state {
            self.node = node_for(&state, &self.store);
            self.state = state;
        }

        if batch.store_changed {
            self.revision += 1;
        }

        if let Some(uri) = batch.exported {
            self.exported = Some(uri);
        }

        if let Some(text) = batch.notice {
            self.arm_toast(text, StatusTone::Info, cx);
        }

        cx.notify();
    }

    /// Consumes session updates in a foreground task until the session stops,
    /// coalescing any immediately buffered burst into a single UI update.
    pub(crate) fn run_updates(&mut self, cx: &mut Context<Ui>) {
        // Subscribe first, then read the state: nothing sent in between is lost.
        let mut updates = self.session.subscribe();

        self.sync_state(cx);
        self.bump(cx);

        self.updates_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let first = updates.recv().await;
                let (batch, closed) = drain_update_batch(&mut updates, first);

                if !batch.is_empty()
                    && this
                        .update(cx, |this, cx| this.apply_update_batch(batch, cx))
                        .is_err()
                {
                    break;
                }

                if closed {
                    break;
                }
            }
        }));
    }

    /// Opens `thread`. The shell's opening effect marks it read once the view
    /// has been observed, so a message that lands in between is not marked
    /// read before the chat has seen it.
    pub fn select(&mut self, thread: ThreadId, cx: &mut Context<Ui>) {
        // Forget the last open so clicking the open thread marks it read again.
        self.opened = None;
        self.view = View::Thread(thread);
        self.reveal = None;
        cx.notify();
    }

    /// Opens the thread of `rendered` and has its chat scroll to message `id`
    /// and flash it. `rendered` is the node and channel the clicked result
    /// was drawn for; if the radio or the slot's channel has changed since,
    /// nothing opens and the user is told.
    pub(crate) fn open_message(&mut self, rendered: &ChatTarget, id: i64, cx: &mut Context<Ui>) {
        let live = ChatTarget::of(&self.store, self.node.clone(), rendered.thread.clone());
        let connected = connected_node(&self.session.state());

        if live != *rendered || connected.is_some_and(|n| Some(&n) != rendered.node.as_ref()) {
            self.show_cancelled(cx);

            return;
        }

        self.select(rendered.thread.clone(), cx);
        self.reveal = Some(id);
        cx.notify();
    }

    /// Opens the conversation of row `id` of `node`, for a click on its
    /// notification, and asks the shell to raise the window. A click that
    /// races a radio switch is dropped, so it never opens another radio's
    /// history; so is a row whose channel is gone.
    pub(crate) fn open_notification(&mut self, node: &str, id: i64, cx: &mut Context<Ui>) {
        let held = connected_node(&self.session.state());

        if held.as_deref() != Some(node) || self.node.as_deref() != Some(node) {
            return;
        }

        match self.store.message(node, id) {
            Ok(Some(message)) => {
                // The row's current slot, so a moved channel opens where it is now.
                self.select(message.thread, cx);
                self.raise_window = true;
                cx.notify();
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("open notification: {e}"),
        }
    }

    /// Sets when `thread` raises a notification, on the current node.
    pub fn set_notify(&mut self, thread: &ThreadId, mode: NotifyMode, cx: &mut Context<Ui>) {
        let Some(node) = self.node.clone() else {
            return;
        };

        if let Err(e) = self.store.set_notify(&node, thread, mode) {
            self.report("Could not change notifications", &e, cx);
        }

        self.bump(cx);
    }

    /// Shows or hides the sidebar.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Ui>) {
        self.sidebar_open = !self.sidebar_open;
        self.folded = false;
        cx.notify();
    }

    /// Opens the sidebar if needed and asks its search box for focus.
    fn open_search(&mut self, cx: &mut Context<Ui>) {
        self.sidebar_open = true;
        self.focus_search = true;
        self.folded = false;
        cx.notify();
    }

    /// Takes the window width in pixels. Becoming narrower than the sidebar
    /// plus [`MAIN_MIN`] hides the sidebar; widening past that again shows
    /// it, unless it was shown or hidden by hand in between.
    pub fn set_window_width(&mut self, width: f64, cx: &mut Context<Ui>) {
        let narrow = width < f64::from(self.sidebar_width + MAIN_MIN);

        if narrow == self.narrow {
            return;
        }

        self.narrow = narrow;

        if narrow && self.sidebar_open {
            self.sidebar_open = false;
            self.folded = true;
            cx.notify();
        } else if !narrow && self.folded {
            self.sidebar_open = true;
            self.folded = false;
            cx.notify();
        }
    }

    /// Runs the action of a global key chord.
    fn run_shortcut(&mut self, shortcut: Shortcut, cx: &mut Context<Ui>) {
        match shortcut {
            Shortcut::ToggleSidebar => self.toggle_sidebar(cx),
            Shortcut::FocusSearch => self.open_search(cx),
            Shortcut::OpenSettings => {
                if !matches!(self.view, View::Settings(_)) {
                    self.open_settings(SettingsTab::Connection, cx);
                }
            }
        }
    }

    /// Takes new text for the search box. From [`MIN_SEARCH_CHARS`] on the
    /// main region shows the results, remembering the view they replace;
    /// shorter text brings that view back.
    pub fn set_search(&mut self, text: String, cx: &mut Context<Ui>) {
        let active = text.trim().chars().count() >= MIN_SEARCH_CHARS;
        let current = self.view.clone();

        self.search = text.clone();

        match (active, current) {
            (true, View::Search(_)) => self.view = View::Search(text),
            (true, other) => {
                self.before_search = Some(other);
                self.view = View::Search(text);
            }
            (false, View::Search(_)) => {
                self.view = self.before_search.take().unwrap_or(View::None);
            }
            (false, _) => {}
        }

        cx.notify();
    }

    /// Shows the settings at `tab`, remembering the view they replace.
    pub fn open_settings(&mut self, tab: SettingsTab, cx: &mut Context<Ui>) {
        if !matches!(self.view, View::Settings(_)) {
            self.before_settings = Some(self.view.clone());
        }

        self.view = View::Settings(tab);
        cx.notify();
    }

    /// Leaves the settings for the view they replaced.
    pub fn close_settings(&mut self, cx: &mut Context<Ui>) {
        self.view = self.before_settings.take().unwrap_or(View::None);
        cx.notify();
    }

    /// Updates the sidebar width during a divider drag without saving it.
    pub fn drag_to(&mut self, width: u32, cx: &mut Context<Ui>) {
        let clamped = clamp_sidebar(width);

        // Skip the notification at a limit, or every pointer move would re-render.
        if self.sidebar_width != clamped {
            self.sidebar_width = clamped;
            cx.notify();
        }
    }

    /// Ends a divider drag and saves the new width when it changed. UI-test
    /// mode keeps it in memory only.
    pub fn end_drag(&mut self, width: u32, cx: &mut Context<Ui>) {
        let clamped = clamp_sidebar(width);
        let changed = self.sidebar_width != clamped;

        self.sidebar_width = clamped;

        let Some(updated) = with_sidebar_width(&self.config, clamped) else {
            if changed {
                cx.notify();
            }

            return;
        };

        self.config = updated.clone();
        cx.notify();

        if self.ui_test {
            return;
        }

        if let Err(e) = updated.save() {
            self.report("Could not save settings", &e, cx);
        }
    }

    /// The node id of the connected radio, `None` unless the session is
    /// connected. Reads the state at call time.
    pub fn connected_node(&self) -> Option<String> {
        connected_node(&self.state)
    }

    /// Sends `cmd` so that the session runs it only while it is still
    /// connected to `node` and `guard` holds. The check happens in the
    /// session, so it covers state changes this UI has not consumed yet.
    pub fn send_guarded(&self, node: &str, guard: Guard, cmd: Command) {
        self.session.send(Command::Guarded {
            node: node.to_string(),
            guard,
            cmd: Box::new(cmd),
        });
    }

    /// Marks the open thread read once per (thread, node) pair; covers a
    /// thread opened before the node was known.
    pub fn mark_open_read(&mut self, cx: &mut Context<Ui>) {
        let (View::Thread(thread), Some(node)) = (self.view.clone(), self.node.clone()) else {
            return;
        };
        let key = (thread, node);

        if self.opened.as_ref() == Some(&key) {
            return;
        }

        self.opened = Some(key.clone());
        self.mark_read_on(&key.1, &key.0, cx);
    }

    /// Marks `thread` read.
    pub fn mark_read(&mut self, thread: &ThreadId, cx: &mut Context<Ui>) {
        if let Some(node) = self.node.clone() {
            self.mark_read_on(&node, thread, cx);
        }
    }

    /// Marks `thread` of `node` read and bumps the revision.
    fn mark_read_on(&mut self, node: &str, thread: &ThreadId, cx: &mut Context<Ui>) {
        if let Err(e) = self.store.mark_read(node, thread) {
            self.report("Could not mark as read", &e, cx);
        }

        self.bump(cx);
    }

    /// Marks `thread` unread. When it is the open thread the selection is
    /// cleared, or the open-thread rules would mark it read again.
    pub fn mark_unread(&mut self, thread: &ThreadId, cx: &mut Context<Ui>) {
        let Some(node) = self.node.clone() else {
            return;
        };

        if let Err(e) = self.store.mark_unread(&node, thread) {
            self.report("Could not mark as unread", &e, cx);
        }

        if self.view == View::Thread(thread.clone()) {
            self.view = View::None;
            self.opened = None;
        }

        self.bump(cx);
    }

    /// Takes direct conversation `thread` off the sidebar until its next
    /// message. When it is the open thread the selection is cleared.
    pub fn archive(&mut self, thread: &ThreadId, cx: &mut Context<Ui>) {
        let Some(node) = self.node.clone() else {
            return;
        };

        if let Err(e) = self.store.archive(&node, thread) {
            self.report("Could not archive", &e, cx);
        }

        if self.view == View::Thread(thread.clone()) {
            self.view = View::None;
            self.opened = None;
        }

        self.bump(cx);
    }

    /// Puts archived direct conversation `thread` back on the sidebar.
    pub fn unarchive(&mut self, thread: &ThreadId, cx: &mut Context<Ui>) {
        let Some(node) = self.node.clone() else {
            return;
        };

        if let Err(e) = self.store.unarchive(&node, thread) {
            self.report("Could not unarchive", &e, cx);
        }

        self.bump(cx);
    }

    /// Marks every conversation read.
    pub fn mark_all_read(&mut self, cx: &mut Context<Ui>) {
        let Some(node) = self.node.clone() else {
            return;
        };

        if let Err(e) = self.store.mark_all_read(&node) {
            self.report("Could not mark all as read", &e, cx);
        }

        self.bump(cx);
    }

    /// Selects the next or previous visible conversation in sidebar order,
    /// optionally skipping conversations with zero unread messages.
    fn step_thread_view(&mut self, forward: bool, unread_only: bool, cx: &mut Context<Ui>) {
        let threads = self.cached_threads();
        let current = match &self.view {
            View::Thread(thread) => Some(thread),
            _ => None,
        };

        if let Some(target) = step_thread(&threads, current, forward, unread_only) {
            self.select(target, cx);
        }
    }

    /// Selects the `index`-th visible conversation in sidebar order, if present.
    fn select_nth_thread(&mut self, index: usize, cx: &mut Context<Ui>) {
        let threads = self.cached_threads();

        if let Some(target) = nth_thread(&threads, index) {
            self.select(target, cx);
        }
    }
}

/// Root view of the Hedgerow window: owns [`Ui`], the sidebar, resizable
/// panes, the focus net, theme updates, the notifier, clock ticks, window
/// bounds and title, the exit hook, and the main pane.
pub struct Shell {
    /// Central application state shared with every view.
    ui: Entity<Ui>,
    /// Left sidebar view entity, mounted while the sidebar is open and dropped
    /// when it closes so local state starts fresh on reopen.
    sidebar: Option<Entity<Sidebar>>,
    /// Contacts view entity, mounted while [`View::Contacts`] is active and
    /// dropped when another view replaces it so filters and dialogs start fresh.
    contacts: Option<Entity<Contacts>>,
    /// Active chat view entity and the [`ChatTarget::key`] it was mounted for,
    /// remounted whenever the key changes so drafts and local state belong to
    /// one node and one channel.
    chat: Option<(String, Entity<Chat>)>,
    /// Settings view entity, mounted while [`View::Settings`] is active and
    /// dropped when another view replaces it so drafts start fresh on reopen.
    pub(crate) settings: Option<Entity<Settings>>,
    /// Message search view entity, mounted while [`View::Search`] is active
    /// and dropped when another view replaces it so in-flight searches cancel.
    search: Option<Entity<Search>>,
    /// Contact card export dialog, mounted while [`Ui::exported`] is `Some`.
    export_dialog: Option<Entity<ExportDialog>>,
    /// Command palette overlay, mounted while [`Ui::palette_open`] is `true`
    /// and dropped on close so filter state starts fresh.
    palette: Option<Entity<Palette>>,
    /// Resizable split state shared with `h_resizable`.
    resizable: Entity<ResizableState>,
    /// Whether `resizable.is_resizing()` was true on the last notification.
    was_resizing: bool,
    /// Open input layers tracked by paint priority for the focus net.
    layers: LayerStack,
    /// Active Omarchy theme, if one is present on disk.
    theme: Option<Theme>,
    /// Root keyboard focus handle.
    focus_handle: FocusHandle,
    /// Last window title set on the platform window, to skip redundant updates.
    last_title: String,
    /// `(view, node)` seen by the last render, to schedule opening reads after
    /// a frame is drawn when either changes.
    last_view_node: Option<(View, Option<String>)>,
    /// Whether the first frame log marker has already been emitted.
    logged_first_frame: bool,
    /// Window and entity subscriptions kept alive with the shell.
    _subscriptions: Vec<Subscription>,
    /// Background tasks owned by the shell (theme watch, notifier, clicks,
    /// clock tick, exit hook). Declared before `_theme_watcher` so the channel
    /// receiver drops before the watcher thread stops and drops its sender.
    _tasks: Vec<Task<()>>,
    /// Keeps the Omarchy theme watcher alive while the shell lives.
    _theme_watcher: Option<Watcher>,
}

impl Shell {
    /// Creates the root shell view, builds and wires [`Ui`], applies the
    /// initial theme, starts background tasks, and takes focus.
    pub fn new(boot: &Boot, window: &mut Window, cx: &mut Context<Shell>) -> Shell {
        let initial_theme = boot.theme.as_deref().and_then(|path| {
            if path == theme::omarchy_theme_path() {
                theme::detect()
            } else {
                theme::detect_at(path)
            }
        });

        theme::apply(initial_theme.as_ref(), window.appearance(), cx);
        set_window_focused(window.is_window_active());

        let ui = cx.new(|_| Ui::new(boot));
        let width = f64::from(window.viewport_size().width);

        ui.update(cx, |ui, cx| {
            ui.set_window_width(width, cx);
            ui.run_updates(cx);
        });

        let focus_handle = cx.focus_handle();
        let layers = LayerStack::default();
        let resizable = cx.new(|_| ResizableState::default());
        let sidebar = ui.read(cx).sidebar_open.then(|| {
            cx.new(|cx| Sidebar::new(ui.clone(), layers.clone(), focus_handle.clone(), window, cx))
        });
        let contacts = matches!(ui.read(cx).view, View::Contacts).then(|| {
            cx.new(|cx| Contacts::new(ui.clone(), layers.clone(), focus_handle.clone(), window, cx))
        });
        let chat = Self::chat_target(&ui, cx).map(|target| {
            let key = target.key();
            let view = cx.new(|cx| {
                Chat::new(
                    ui.clone(),
                    layers.clone(),
                    focus_handle.clone(),
                    target,
                    window,
                    cx,
                )
            });

            (key, view)
        });
        let settings = matches!(ui.read(cx).view, View::Settings(_)).then(|| {
            cx.new(|cx| Settings::new(ui.clone(), layers.clone(), focus_handle.clone(), window, cx))
        });
        let search = matches!(ui.read(cx).view, View::Search(_))
            .then(|| cx.new(|cx| Search::new(ui.clone(), cx)));
        let export_dialog =
            ui.read(cx).exported.clone().map(|uri| {
                cx.new(|cx| ExportDialog::new(ui.clone(), layers.clone(), uri, window, cx))
            });
        let palette = ui.read(cx).palette_open.then(|| {
            let opening_gen = ui.read(cx).palette_gen;

            cx.new(|cx| {
                Palette::new(
                    ui.clone(),
                    layers.clone(),
                    focus_handle.clone(),
                    opening_gen,
                    window,
                    cx,
                )
            })
        });

        let observe_ui = cx.observe_in(&ui, window, |this, ui, window, cx| {
            if ui.read(cx).raise_window {
                ui.update(cx, |ui, _| {
                    ui.raise_window = false;
                });
                window.activate_window();
            }

            this.sync_sidebar(window, cx);
            this.sync_contacts(window, cx);
            this.sync_chat(window, cx);
            this.sync_settings(window, cx);
            this.sync_search(cx);
            this.sync_export(window, cx);
            this.sync_palette(window, cx);
            cx.notify();
        });
        let observe_resizable = cx.observe(&resizable, |this, resizable, cx| {
            let state = resizable.read(cx);
            let resizing = state.is_resizing();

            if resizing && let Some(&w) = state.sizes().first() {
                let width = w.as_f32().round().max(0.0) as u32;

                this.ui.update(cx, |ui, cx| ui.drag_to(width, cx));
            }

            if resizing != this.was_resizing {
                this.was_resizing = resizing;
                cx.notify();
            }
        });
        let observe_focus_lost = cx.on_focus_lost(window, |this, window, cx| {
            this.layers.apply_net(&this.focus_handle, window, cx);
        });
        let observe_appearance = cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme.is_some() {
                return;
            }

            theme::apply(None, window.appearance(), cx);
            window.refresh();
            cx.notify();
        });
        let observe_activation = cx.observe_window_activation(window, |_, window, _| {
            set_window_focused(window.is_window_active());
        });
        let observe_bounds = cx.observe_window_bounds(window, |this, window, cx| {
            let width = f64::from(window.viewport_size().width);

            this.ui.update(cx, |ui, cx| ui.set_window_width(width, cx));
        });

        let mut tasks = Vec::new();
        let theme_watcher = boot.theme.as_deref().and_then(|path| {
            let (tx, mut rx) = unbounded_channel();
            let send = move |t| {
                // The receiver is gone only at shutdown.
                let _ = tx.send(t);
            };
            let watched = if path == theme::omarchy_theme_path() {
                theme::watch(send)
            } else {
                theme::watch_at(path, send)
            };
            let watcher = watched
                .inspect_err(|e| tracing::warn!("watch theme: {e}"))
                .ok()
                .flatten()?;

            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Some(t) = rx.recv().await {
                    let ok = this.update_in(cx, |this, window, cx| {
                        this.theme = Some(t.clone());
                        theme::apply(Some(&t), window.appearance(), cx);
                        window.refresh();
                        cx.notify();
                    });

                    if ok.is_err() {
                        break;
                    }
                }
            }));

            Some(watcher)
        });

        // Clicks on notifications come from notify-rust's threads; a tokio
        // channel carries them to the UI thread.
        let (clicks_tx, mut clicks_rx) = unbounded_channel();
        let weak_ui = ui.downgrade();

        tasks.push(cx.spawn(async move |_, cx| {
            notifier::run(weak_ui, clicks_tx, cx).await;
        }));

        let weak_ui = ui.downgrade();

        tasks.push(cx.spawn(async move |_, cx| {
            while let Some((node, id)) = clicks_rx.recv().await {
                let ok = weak_ui.update(cx, |ui, cx| ui.open_notification(&node, id, cx));

                if ok.is_err() {
                    break;
                }
            }
        }));

        let weak_ui = ui.downgrade();

        tasks.push(cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(CLOCK_TICK_SECS))
                    .await;

                let ok = weak_ui.update(cx, |ui, cx| {
                    ui.now = now_secs();
                    cx.notify();
                });

                if ok.is_err() {
                    break;
                }
            }
        }));

        if let Some(ms) = boot.hooks.exit_after_ms {
            tasks.push(cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                cx.update(|cx| cx.quit());
            }));
        }

        window.focus(&focus_handle, cx);

        Shell {
            ui,
            sidebar,
            contacts,
            chat,
            settings,
            search,
            export_dialog,
            palette,
            resizable,
            was_resizing: false,
            layers,
            theme: initial_theme,
            focus_handle,
            last_title: String::new(),
            last_view_node: None,
            logged_first_frame: false,
            _subscriptions: vec![
                observe_ui,
                observe_resizable,
                observe_focus_lost,
                observe_appearance,
                observe_activation,
                observe_bounds,
            ],
            _tasks: tasks,
            _theme_watcher: theme_watcher,
        }
    }

    /// Keeps `self.sidebar` mounted while the sidebar is open and drops it when
    /// closed so local state starts fresh on reopen.
    fn sync_sidebar(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        if self.ui.read(cx).sidebar_open {
            if self.sidebar.is_none() {
                self.sidebar = Some(cx.new(|cx| {
                    Sidebar::new(
                        self.ui.clone(),
                        self.layers.clone(),
                        self.focus_handle.clone(),
                        window,
                        cx,
                    )
                }));
            }
        } else {
            self.sidebar = None;
        }
    }

    /// Keeps `self.contacts` mounted while [`View::Contacts`] is active and
    /// drops it otherwise so filters and dialogs start fresh on re-entry.
    fn sync_contacts(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        if matches!(self.ui.read(cx).view, View::Contacts) {
            if self.contacts.is_none() {
                self.contacts = Some(cx.new(|cx| {
                    Contacts::new(
                        self.ui.clone(),
                        self.layers.clone(),
                        self.focus_handle.clone(),
                        window,
                        cx,
                    )
                }));
            }
        } else if let Some(contacts) = self.contacts.take() {
            contacts.read(cx).clear_layers(cx);
        }
    }

    /// Resolves the [`ChatTarget`] for the currently open thread, or `None`
    /// when the main region does not show a thread.
    fn chat_target(ui: &Entity<Ui>, cx: &gpui_kit::App) -> Option<ChatTarget> {
        let ui = ui.read(cx);

        match &ui.view {
            View::Thread(thread) => Some(ui.cached_chat_target(thread.clone())),
            _ => None,
        }
    }

    /// Keeps `self.chat` mounted for the active [`ChatTarget`] and remounts it
    /// whenever [`ChatTarget::key`] changes so drafts never cross nodes or
    /// replaced channel slots.
    fn sync_chat(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        let Some(target) = Self::chat_target(&self.ui, cx) else {
            if let Some((_, old_chat)) = self.chat.take() {
                old_chat.update(cx, |chat, cx| {
                    chat.flush_draft(cx);
                    chat.clear_layers();
                });
            }

            return;
        };
        let key = target.key();

        if self.chat.as_ref().map(|(k, _)| k.as_str()) != Some(key.as_str()) {
            if let Some((_, old_chat)) = self.chat.take() {
                old_chat.update(cx, |chat, cx| {
                    chat.flush_draft(cx);
                    chat.clear_layers();
                });
            }

            let chat = cx.new(|cx| {
                Chat::new(
                    self.ui.clone(),
                    self.layers.clone(),
                    self.focus_handle.clone(),
                    target,
                    window,
                    cx,
                )
            });

            self.chat = Some((key, chat));
        }
    }

    /// Keeps `self.settings` mounted while [`View::Settings`] is active and
    /// drops it otherwise so unsaved drafts and confirmations start fresh on
    /// reopen.
    fn sync_settings(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        if matches!(self.ui.read(cx).view, View::Settings(_)) {
            if self.settings.is_none() {
                self.settings = Some(cx.new(|cx| {
                    Settings::new(
                        self.ui.clone(),
                        self.layers.clone(),
                        self.focus_handle.clone(),
                        window,
                        cx,
                    )
                }));
            }
        } else if let Some(settings) = self.settings.take() {
            settings.read(cx).clear_layers(cx);
        }
    }

    /// Keeps `self.search` mounted while [`View::Search`] is active and drops
    /// it otherwise so any in-flight background search task is cancelled.
    fn sync_search(&mut self, cx: &mut Context<Shell>) {
        if matches!(self.ui.read(cx).view, View::Search(_)) {
            if self.search.is_none() {
                self.search = Some(cx.new(|cx| Search::new(self.ui.clone(), cx)));
            }
        } else {
            self.search = None;
        }
    }

    /// Keeps `self.export_dialog` mounted while [`Ui::exported`] is `Some` and
    /// restores focus via the layer stack when it closes.
    fn sync_export(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        if let Some(uri) = self.ui.read(cx).exported.clone() {
            if self.export_dialog.is_none() {
                self.export_dialog = Some(cx.new(|cx| {
                    ExportDialog::new(self.ui.clone(), self.layers.clone(), uri, window, cx)
                }));
            }
        } else if let Some(dialog) = self.export_dialog.take() {
            self.layers.remove(dialog.read(cx).focus_handle());
            self.layers.apply_net(&self.focus_handle, window, cx);
        }
    }

    /// Keeps `self.palette` mounted while [`Ui::palette_open`] is `true`,
    /// dropping it on close so filter state starts fresh on reopen.
    fn sync_palette(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        let (open, opening_gen) = {
            let ui = self.ui.read(cx);

            (ui.palette_open, ui.palette_gen)
        };

        if open {
            let needs_remount = self
                .palette
                .as_ref()
                .is_none_or(|p| p.read(cx).opening_gen() != opening_gen);

            if needs_remount {
                if let Some(old) = self.palette.take() {
                    old.read(cx).clear_layers();
                }

                self.palette = Some(cx.new(|cx| {
                    Palette::new(
                        self.ui.clone(),
                        self.layers.clone(),
                        self.focus_handle.clone(),
                        opening_gen,
                        window,
                        cx,
                    )
                }));
            }
        } else if let Some(old) = self.palette.take() {
            old.read(cx).clear_layers();
            self.layers.apply_net(&self.focus_handle, window, cx);
        }
    }

    /// Returns a handle to the mounted [`Palette`] entity when open, for tests.
    #[cfg(test)]
    pub(crate) fn palette_entity(&self) -> Option<Entity<Palette>> {
        self.palette.clone()
    }

    /// Returns a handle to the shell's [`Ui`] state entity.
    #[cfg(test)]
    pub fn ui(&self) -> &Entity<Ui> {
        &self.ui
    }

    /// Returns the number of cached hits held by the mounted [`Search`] view,
    /// or `None` when [`Search`] is not mounted.
    #[cfg(test)]
    pub(crate) fn search_hits_len(&self, cx: &gpui_kit::App) -> Option<usize> {
        self.search
            .as_ref()
            .map(|search| search.read(cx).hits_len())
    }

    /// Returns the mounted chat composer's [`gpui_kit::component::input::TextareaState`]
    /// when a thread is open.
    #[cfg(test)]
    pub(crate) fn composer_input(
        &self,
        cx: &gpui_kit::App,
    ) -> Option<Entity<gpui_kit::component::input::TextareaState>> {
        self.chat
            .as_ref()
            .map(|(_, chat)| chat.read(cx).composer_input(cx))
    }

    /// Returns the mounted chat view's [`gpui_kit::ListState`] when a thread is
    /// open.
    #[cfg(test)]
    pub(crate) fn chat_list_state(&self, cx: &gpui_kit::App) -> Option<gpui_kit::ListState> {
        self.chat
            .as_ref()
            .map(|(_, chat)| chat.read(cx).list_state())
    }

    /// Returns the ids of all messages currently loaded into the mounted chat
    /// view.
    #[cfg(test)]
    pub(crate) fn chat_loaded_message_ids(&self, cx: &gpui_kit::App) -> Option<Vec<i64>> {
        self.chat
            .as_ref()
            .map(|(_, chat)| chat.read(cx).loaded_message_ids())
    }

    /// Returns the day separator labels currently present in the mounted chat
    /// view's row list.
    #[cfg(test)]
    pub(crate) fn chat_day_labels(&self, cx: &gpui_kit::App) -> Option<Vec<String>> {
        self.chat
            .as_ref()
            .map(|(_, chat)| chat.read(cx).day_labels())
    }

    /// Returns a handle to the mounted chat view's dropped reveal-center
    /// callback counter for deterministic stale-callback tests.
    #[cfg(test)]
    pub(crate) fn chat_reveal_center_dropped(
        &self,
        cx: &gpui_kit::App,
    ) -> Option<std::rc::Rc<std::cell::Cell<u64>>> {
        self.chat
            .as_ref()
            .map(|(_, chat)| chat.read(cx).reveal_center_dropped())
    }

    /// Returns a strong handle to the mounted [`Chat`] entity when a thread is
    /// open, for tests verifying delivery-time guards while the entity is alive.
    #[cfg(test)]
    pub(crate) fn chat_entity(&self) -> Option<Entity<Chat>> {
        self.chat.as_ref().map(|(_, chat)| chat.clone())
    }

    /// Returns a strong handle to the mounted chat's [`crate::views::composer::Composer`]
    /// entity when a thread is open.
    #[cfg(test)]
    pub(crate) fn chat_composer(
        &self,
        cx: &gpui_kit::App,
    ) -> Option<Entity<crate::views::composer::Composer>> {
        self.chat
            .as_ref()
            .map(|(_, chat)| chat.read(cx).composer_entity())
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.logged_first_frame {
            self.logged_first_frame = true;
            tracing::info!("first frame");
        }

        self.layers.clear();
        self.sync_sidebar(window, cx);
        self.sync_contacts(window, cx);
        self.sync_chat(window, cx);
        self.sync_settings(window, cx);
        self.sync_search(cx);
        self.sync_export(window, cx);
        self.sync_palette(window, cx);

        let (view, node, opened_is_none, unread, sidebar_open, sidebar_width) = {
            let ui = self.ui.read(cx);
            let unread = ui.cached_unread_total();

            (
                ui.view.clone(),
                ui.node.clone(),
                ui.opened.is_none(),
                unread,
                ui.sidebar_open,
                ui.sidebar_width,
            )
        };
        let title = window_title(unread);

        if title != self.last_title {
            self.last_title = title.clone();
            window.set_window_title(&title);
        }

        let view_node = (view.clone(), node.clone());
        let reselected = matches!(&view, View::Thread(_)) && node.is_some() && opened_is_none;

        if self.last_view_node.as_ref() != Some(&view_node) || reselected {
            let expected = view_node.clone();

            self.last_view_node = Some(view_node);

            let ui = self.ui.clone();

            window.on_next_frame(move |_, cx| {
                ui.update(cx, |ui, cx| {
                    if ui.view == expected.0 && ui.node == expected.1 {
                        ui.mark_open_read(cx);
                    }
                });
            });
        }

        let layers_net = self.layers.clone();
        let root_focus = self.focus_handle.clone();

        window.defer(cx, move |window, cx| {
            layers_net.apply_net(&root_focus, window, cx);
        });

        let resizing = self.resizable.read(cx).is_resizing();
        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let sidebar_bg = theme.sidebar;
        let show_sidebar_title = format!("Show sidebar ({})", format::chord("B"));
        let ui_expand = self.ui.clone();
        let ui_resize = self.ui.clone();
        let shell_entity = cx.entity().clone();
        let main_content = match &view {
            View::None => {
                let circle = format::pill_colors(theme.primary, bg);
                let hint = |chord: String, label: &'static str| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(views::kbd_badge(chord, cx))
                        .child(views::text(label))
                };

                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .p(views::GUTTER)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .w(px(52.))
                            .h(px(52.))
                            .rounded_full()
                            .bg(circle.bg)
                            .border_1()
                            .border_color(circle.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                views::extra_icon(AssetIconName::RadioTower)
                                    .with_size(px(24.))
                                    .text_color(circle.fg),
                            ),
                    )
                    .child(
                        div()
                            .text_size(views::TEXT_TITLE)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(views::text("Select a conversation")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(14.))
                            .text_size(views::TEXT_CAPTION)
                            .text_color(muted)
                            .child(hint(format::chord("K"), "Quick switcher"))
                            .child(hint(format::chord("F"), "Search"))
                            .child(hint("Alt+↑↓".to_string(), "Switch thread")),
                    )
                    .into_any_element()
            }
            View::Search(_) => self.search.clone().map_or_else(
                || div().flex_1().min_w_0().min_h_0().into_any_element(),
                IntoElement::into_any_element,
            ),
            View::Contacts => self.contacts.clone().map_or_else(
                || div().flex_1().min_w_0().min_h_0().into_any_element(),
                IntoElement::into_any_element,
            ),
            View::Thread(_) => self.chat.as_ref().map_or_else(
                || div().flex_1().min_w_0().min_h_0().into_any_element(),
                |(_, chat)| chat.clone().into_any_element(),
            ),
            View::Settings(_) => self.settings.clone().map_or_else(
                || div().flex_1().min_w_0().min_h_0().into_any_element(),
                IntoElement::into_any_element,
            ),
        };
        let sheet = div()
            .id("main-sheet")
            .test_support()
            .size_full()
            .overflow_hidden()
            .rounded(views::RADIUS_SHEET)
            .bg(bg)
            .border_1()
            .border_color(theme::mix_hsla(border, 0.72, sidebar_bg))
            .flex()
            .flex_col()
            .when(!sidebar_open, |d| {
                d.child(
                    div()
                        .id("main-bar")
                        .test_support()
                        .flex_none()
                        .h(views::BAR_H)
                        .pt(px(1.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            Button::new("show-sidebar")
                                .ghost()
                                .size(views::CONTROL_H)
                                .icon(IconName::PanelLeftOpen)
                                .accessibility_label(show_sidebar_title.clone())
                                .tooltip(show_sidebar_title)
                                .on_click(move |_, _, cx| {
                                    ui_expand.update(cx, |ui, cx| ui.toggle_sidebar(cx));
                                }),
                        ),
                )
            })
            .child(main_content);
        let main_pane = div()
            .id("main")
            .test_support()
            .key_context("Main")
            .size_full()
            .py(views::TRAY_GAP)
            .pr(views::TRAY_GAP)
            .when(!sidebar_open, |d| d.pl(views::TRAY_GAP))
            .child(sheet);
        let panes = h_resizable("panes")
            .with_state(&self.resizable)
            .with_handle_appearance(Rc::new(|handle, _, cx| {
                let (height, opacity) = match handle.state() {
                    // Returning None restores the toolkit's resting divider.
                    ResizeHandleState::Idle => return Some(div().into_any_element()),
                    ResizeHandleState::Hovered => (20., 0.45),
                    ResizeHandleState::Pressed => (28., 0.70),
                    ResizeHandleState::Dragging => (44., 0.95),
                };

                Some(
                    div()
                        .h_full()
                        .w(px(1.))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("resize-grip")
                                .test_support()
                                .flex_none()
                                .ml(px(-1.))
                                .w(px(3.))
                                .h(px(height))
                                .rounded_full()
                                .bg(cx.theme().primary.opacity(opacity)),
                        )
                        .into_any_element(),
                )
            }))
            .on_resize(move |state, _, cx| {
                let sizes = state.read(cx).sizes().clone();

                if let Some(&w) = sizes.first() {
                    let width = w.as_f32().round().max(0.0) as u32;

                    ui_resize.update(cx, |ui, cx| {
                        if ui.sidebar_open {
                            ui.end_drag(width, cx);
                        }
                    });
                }

                shell_entity.update(cx, |this, cx| {
                    this.was_resizing = false;
                    cx.notify();
                });
            })
            .child(
                resizable_panel()
                    .visible(sidebar_open)
                    .size(px(sidebar_width as f32))
                    .size_range(px(SIDEBAR_MIN as f32)..px(SIDEBAR_MAX as f32))
                    .fixed()
                    .child(
                        div()
                            .id("sidebar")
                            .test_support()
                            .size_full()
                            .bg(sidebar_bg)
                            .when_some(self.sidebar.clone(), |d, sidebar| d.child(sidebar)),
                    ),
            )
            .child(resizable_panel().child(main_pane));
        let toast = views::toast::render(&self.ui, cx);

        div()
            .id("shell")
            .test_support()
            .key_context("Shell")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.run_shortcut(Shortcut::ToggleSidebar, cx));
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.run_shortcut(Shortcut::FocusSearch, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.run_shortcut(Shortcut::OpenSettings, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenPalette, _, cx| {
                this.ui.update(cx, |ui, cx| ui.open_palette(cx));
            }))
            .on_action(cx.listener(|this, _: &Close, _, cx| {
                if matches!(this.ui.read(cx).view, View::Settings(_)) {
                    this.ui.update(cx, |ui, cx| ui.close_settings(cx));
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &NextThread, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.step_thread_view(true, false, cx));
            }))
            .on_action(cx.listener(|this, _: &PrevThread, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.step_thread_view(false, false, cx));
            }))
            .on_action(cx.listener(|this, _: &NextUnreadThread, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.step_thread_view(true, true, cx));
            }))
            .on_action(cx.listener(|this, _: &PrevUnreadThread, _, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.step_thread_view(false, true, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread1, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(0, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread2, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(1, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread3, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(2, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread4, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(3, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread5, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(4, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread6, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(5, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread7, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(6, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread8, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(7, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectThread9, _, cx| {
                this.ui.update(cx, |ui, cx| ui.select_nth_thread(8, cx));
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(sidebar_bg)
            .text_color(fg)
            .text_size(views::TEXT_BODY)
            .when(resizing, |d| {
                d.child(
                    div()
                        .id("sidebar-resizing")
                        .test_support()
                        .absolute()
                        .size_0(),
                )
            })
            .child(div().flex_1().min_w_0().min_h_0().w_full().child(panes))
            .when_some(self.export_dialog.clone(), |d, dialog| d.child(dialog))
            .when_some(self.palette.clone(), |d, palette| d.child(palette))
            .when_some(toast, |d, t| d.child(t))
    }
}

#[cfg(test)]
mod tests {
    use hedgerow_core::fixtures;

    use super::*;

    mod parse_start {
        use super::*;

        #[test]
        fn should_parse_a_channel_thread() {
            assert_eq!(
                View::parse_start("thread:channel:2"),
                Some(View::Thread(ThreadId::Channel(2)))
            );
        }

        #[test]
        fn should_parse_a_contact_thread() {
            assert_eq!(
                View::parse_start("thread:contact:a1a1a1a1a1a1"),
                Some(View::Thread(ThreadId::Contact("a1a1a1a1a1a1".into())))
            );
        }

        #[test]
        fn should_parse_contacts() {
            assert_eq!(View::parse_start("contacts"), Some(View::Contacts));
        }

        #[test]
        fn should_parse_each_settings_tab() {
            for (value, tab) in [
                ("settings:connection", SettingsTab::Connection),
                ("settings:device", SettingsTab::Device),
                ("settings:channels", SettingsTab::Channels),
            ] {
                assert_eq!(
                    View::parse_start(value),
                    Some(View::Settings(tab)),
                    "{value}"
                );
            }
        }

        #[test]
        fn should_ignore_unknown_values() {
            for value in [
                "",
                "contact",
                "settings",
                "settings:",
                "settings:other",
                "thread:",
                "thread:channel:",
                "thread:channel:x",
                "thread:channel:300",
                "thread:contact:",
                "thread:room:1",
            ] {
                assert_eq!(View::parse_start(value), None, "{value:?}");
            }
        }
    }

    mod clamp_sidebar {
        use super::*;

        #[test]
        fn should_raise_a_narrow_sidebar_to_180() {
            assert_eq!(clamp_sidebar(0), 180);
            assert_eq!(clamp_sidebar(179), 180);
        }

        #[test]
        fn should_cut_a_wide_sidebar_to_480() {
            assert_eq!(clamp_sidebar(481), 480);
            assert_eq!(clamp_sidebar(u32::MAX), 480);
        }

        #[test]
        fn should_keep_the_limits_and_everything_between() {
            assert_eq!(clamp_sidebar(180), 180);
            assert_eq!(clamp_sidebar(260), 260);
            assert_eq!(clamp_sidebar(480), 480);
        }
    }

    mod with_sidebar_width {
        use super::*;

        #[test]
        fn should_return_none_when_the_width_is_unchanged() {
            assert_eq!(with_sidebar_width(&Config::default(), 260), None);
        }

        #[test]
        fn should_change_only_the_sidebar_width() {
            let updated = with_sidebar_width(&Config::default(), 300).unwrap();
            let mut expected = Config::default();

            expected.ui.sidebar_width = 300;

            assert_eq!(updated, expected);
        }
    }

    mod window_title {
        use super::*;

        #[test]
        fn should_be_plain_without_unread() {
            assert_eq!(window_title(0), "Hedgerow");
        }

        #[test]
        fn should_lead_with_the_unread_count() {
            assert_eq!(window_title(7), "(7) Hedgerow");
        }
    }

    mod should_mark_read {
        use super::*;

        #[test]
        fn should_mark_when_a_newer_message_arrives_in_focus() {
            assert!(should_mark_read(Some(4), Some(5), true));
            assert!(should_mark_read(None, Some(1), true));
        }

        #[test]
        fn should_not_mark_when_the_window_is_unfocused() {
            assert!(!should_mark_read(Some(4), Some(5), false));
        }

        #[test]
        fn should_not_mark_when_nothing_newer_arrived() {
            assert!(!should_mark_read(Some(5), Some(5), true));
            assert!(!should_mark_read(Some(5), None, true));
            assert!(!should_mark_read(None, None, true));
        }
    }

    mod node_for {
        use super::*;

        #[test]
        fn should_use_the_connected_device() {
            let store = Store::open_memory().unwrap();
            let device = fixtures::demo_radio().state().device.clone();

            assert_eq!(
                node_for(&ConnState::Connected(device.clone()), &store),
                Some(device.node_id)
            );
        }

        #[test]
        fn should_fall_back_to_the_last_node_when_not_connected() {
            let store = Store::open_memory().unwrap();
            let device = fixtures::demo_radio().state().device.clone();

            store.save_device(&device).unwrap();

            assert_eq!(
                node_for(&ConnState::Disconnected, &store),
                Some(device.node_id)
            );
        }

        #[test]
        fn should_be_none_on_a_first_run() {
            let store = Store::open_memory().unwrap();

            assert_eq!(node_for(&ConnState::Connecting, &store), None);
        }
    }

    mod key_bindings {
        use std::rc::Rc;

        use gpui_kit::{KeyBindingContextPredicate, KeyContext, Keystroke, OperatingSystem};

        use super::*;

        /// Host OS matching the build target, used to resolve `secondary-`.
        fn host_os() -> OperatingSystem {
            if cfg!(target_os = "macos") {
                OperatingSystem::Mac
            } else if cfg!(target_os = "windows") {
                OperatingSystem::Windows
            } else {
                OperatingSystem::Linux
            }
        }

        /// Builds a stack of single-identifier key contexts for predicate checks.
        fn contexts(names: &[&str]) -> Vec<KeyContext> {
            names
                .iter()
                .map(|name| KeyContext::parse(name).unwrap())
                .collect()
        }

        #[test]
        fn should_bind_the_three_chords() {
            let bindings = super::super::key_bindings();

            assert_eq!(bindings.len(), 18);

            let os = host_os();
            let toggle_pred = Rc::new(
                KeyBindingContextPredicate::parse("Shell && !Input && !Main && !Modal").unwrap(),
            );
            let global_pred = Rc::new(
                KeyBindingContextPredicate::parse("(Shell || (Shell > Input)) && !Modal").unwrap(),
            );
            let close_pred =
                Rc::new(KeyBindingContextPredicate::parse("Shell || (Shell > Input)").unwrap());

            assert_eq!(bindings[0].keystrokes().len(), 1);
            assert_eq!(
                bindings[0].keystrokes()[0].inner(),
                &Keystroke::parse_with_os("secondary-b", os).unwrap()
            );
            assert!(bindings[0].action().as_any().is::<ToggleSidebar>());
            assert_eq!(bindings[0].predicate(), Some(Rc::clone(&toggle_pred)));

            assert_eq!(bindings[1].keystrokes().len(), 1);
            assert_eq!(
                bindings[1].keystrokes()[0].inner(),
                &Keystroke::parse_with_os("secondary-f", os).unwrap()
            );
            assert!(bindings[1].action().as_any().is::<FocusSearch>());
            assert_eq!(bindings[1].predicate(), Some(Rc::clone(&global_pred)));

            assert_eq!(bindings[2].keystrokes().len(), 1);
            assert_eq!(
                bindings[2].keystrokes()[0].inner(),
                &Keystroke::parse_with_os("secondary-,", os).unwrap()
            );
            assert!(bindings[2].action().as_any().is::<OpenSettings>());
            assert_eq!(bindings[2].predicate(), Some(Rc::clone(&global_pred)));

            assert_eq!(bindings[3].keystrokes().len(), 1);
            assert_eq!(
                bindings[3].keystrokes()[0].inner(),
                &Keystroke::parse_with_os("escape", os).unwrap()
            );
            assert!(bindings[3].action().as_any().is::<Close>());
            assert_eq!(bindings[3].predicate(), Some(Rc::clone(&close_pred)));

            type ActionCheck = fn(&dyn gpui_kit::Action) -> bool;

            let nav_cases: [(usize, &str, ActionCheck); 14] = [
                (4, "alt-down", |a| a.as_any().is::<NextThread>()),
                (5, "alt-up", |a| a.as_any().is::<PrevThread>()),
                (6, "alt-shift-down", |a| a.as_any().is::<NextUnreadThread>()),
                (7, "alt-shift-up", |a| a.as_any().is::<PrevUnreadThread>()),
                (8, "secondary-1", |a| a.as_any().is::<SelectThread1>()),
                (9, "secondary-2", |a| a.as_any().is::<SelectThread2>()),
                (10, "secondary-3", |a| a.as_any().is::<SelectThread3>()),
                (11, "secondary-4", |a| a.as_any().is::<SelectThread4>()),
                (12, "secondary-5", |a| a.as_any().is::<SelectThread5>()),
                (13, "secondary-6", |a| a.as_any().is::<SelectThread6>()),
                (14, "secondary-7", |a| a.as_any().is::<SelectThread7>()),
                (15, "secondary-8", |a| a.as_any().is::<SelectThread8>()),
                (16, "secondary-9", |a| a.as_any().is::<SelectThread9>()),
                (17, "secondary-k", |a| a.as_any().is::<OpenPalette>()),
            ];

            for (idx, chord, is_action) in nav_cases {
                assert_eq!(bindings[idx].keystrokes().len(), 1, "{chord}");
                assert_eq!(
                    bindings[idx].keystrokes()[0].inner(),
                    &Keystroke::parse_with_os(chord, os).unwrap(),
                    "{chord}"
                );
                assert!(is_action(bindings[idx].action()), "{chord}");
                assert_eq!(
                    bindings[idx].predicate(),
                    Some(Rc::clone(&global_pred)),
                    "{chord}"
                );
            }

            // Verify predicate depth matching across Shell, Main, Input, and Modal.
            assert!(toggle_pred.depth_of(&contexts(&["Shell"])).is_some());
            assert!(
                toggle_pred
                    .depth_of(&contexts(&["Shell", "Main"]))
                    .is_none()
            );
            assert!(
                toggle_pred
                    .depth_of(&contexts(&["Shell", "Input"]))
                    .is_none()
            );
            assert!(
                toggle_pred
                    .depth_of(&contexts(&["Shell", "Modal"]))
                    .is_none()
            );

            assert_eq!(global_pred.depth_of(&contexts(&["Shell"])), Some(1));
            assert_eq!(
                global_pred.depth_of(&contexts(&["Shell", "Input"])),
                Some(2)
            );
            assert!(
                global_pred
                    .depth_of(&contexts(&["Shell", "Modal"]))
                    .is_none()
            );
            assert!(
                global_pred
                    .depth_of(&contexts(&["Shell", "Modal", "Input"]))
                    .is_none()
            );

            assert_eq!(close_pred.depth_of(&contexts(&["Shell"])), Some(1));
            assert_eq!(close_pred.depth_of(&contexts(&["Shell", "Input"])), Some(2));
            assert_eq!(close_pred.depth_of(&contexts(&["Shell", "Modal"])), Some(1));
            assert_eq!(
                close_pred.depth_of(&contexts(&["Shell", "Modal", "Input"])),
                Some(3)
            );
        }
    }

    mod thread_nav {
        use super::*;

        fn summary(thread: ThreadId, unread: u32, archived: bool) -> ThreadSummary {
            ThreadSummary {
                thread,
                title: String::new(),
                last_sender: None,
                last_text: None,
                last_at: None,
                unread,
                notify: NotifyMode::Default,
                archived,
            }
        }

        fn contact(seed: &str) -> ThreadId {
            ThreadId::Contact(seed.repeat(6))
        }

        #[test]
        fn should_order_channels_then_non_archived_contacts() {
            assert!(visible_threads(&[]).is_empty());

            let threads = vec![
                summary(contact("a1"), 1, false),
                summary(ThreadId::Channel(0), 0, false),
                summary(contact("b2"), 3, true),
                summary(ThreadId::Channel(2), 2, false),
                summary(contact("c3"), 0, false),
            ];
            let ids: Vec<ThreadId> = visible_threads(&threads)
                .into_iter()
                .map(|t| t.thread.clone())
                .collect();

            assert_eq!(
                ids,
                vec![
                    ThreadId::Channel(0),
                    ThreadId::Channel(2),
                    contact("a1"),
                    contact("c3"),
                ]
            );
        }

        #[test]
        fn should_step_through_zero_one_and_multiple_threads_with_wrap() {
            assert_eq!(step_thread(&[], None, true, false), None);
            assert_eq!(step_thread(&[], None, false, false), None);

            let single = vec![summary(ThreadId::Channel(0), 0, false)];

            assert_eq!(
                step_thread(&single, Some(&ThreadId::Channel(0)), true, false),
                Some(ThreadId::Channel(0))
            );
            assert_eq!(
                step_thread(&single, Some(&ThreadId::Channel(0)), false, false),
                Some(ThreadId::Channel(0))
            );
            assert_eq!(
                step_thread(&single, None, true, false),
                Some(ThreadId::Channel(0))
            );
            assert_eq!(
                step_thread(&single, None, false, false),
                Some(ThreadId::Channel(0))
            );

            let threads = vec![
                summary(ThreadId::Channel(0), 0, false),
                summary(ThreadId::Channel(1), 0, false),
                summary(contact("a1"), 1, false),
                summary(contact("b2"), 2, true),
            ];

            // Absent current selects first forward, last non-archived backward.
            assert_eq!(
                step_thread(&threads, None, true, false),
                Some(ThreadId::Channel(0))
            );
            assert_eq!(
                step_thread(&threads, None, false, false),
                Some(contact("a1"))
            );
            assert_eq!(
                step_thread(&threads, Some(&contact("b2")), true, false),
                Some(ThreadId::Channel(0))
            );

            // Forward and backward wrap across visible threads only.
            assert_eq!(
                step_thread(&threads, Some(&ThreadId::Channel(0)), true, false),
                Some(ThreadId::Channel(1))
            );
            assert_eq!(
                step_thread(&threads, Some(&contact("a1")), true, false),
                Some(ThreadId::Channel(0))
            );
            assert_eq!(
                step_thread(&threads, Some(&ThreadId::Channel(0)), false, false),
                Some(contact("a1"))
            );
            assert_eq!(
                step_thread(&threads, Some(&contact("a1")), false, false),
                Some(ThreadId::Channel(1))
            );
        }

        #[test]
        fn should_step_only_to_visible_unread_threads() {
            let all_read = vec![
                summary(ThreadId::Channel(0), 0, false),
                summary(contact("a1"), 0, false),
                summary(contact("b2"), 5, true),
            ];

            assert_eq!(step_thread(&all_read, None, true, true), None);
            assert_eq!(step_thread(&all_read, None, false, true), None);
            assert_eq!(
                step_thread(&all_read, Some(&ThreadId::Channel(0)), true, true),
                None
            );

            let mixed = vec![
                summary(ThreadId::Channel(0), 0, false),
                summary(ThreadId::Channel(1), 2, false),
                summary(ThreadId::Channel(2), 0, false),
                summary(contact("a1"), 1, false),
                summary(contact("b2"), 4, true),
                summary(contact("c3"), 0, false),
            ];

            assert_eq!(
                step_thread(&mixed, None, true, true),
                Some(ThreadId::Channel(1))
            );
            assert_eq!(step_thread(&mixed, None, false, true), Some(contact("a1")));
            assert_eq!(
                step_thread(&mixed, Some(&ThreadId::Channel(1)), true, true),
                Some(contact("a1"))
            );
            assert_eq!(
                step_thread(&mixed, Some(&contact("a1")), true, true),
                Some(ThreadId::Channel(1))
            );
            assert_eq!(
                step_thread(&mixed, Some(&contact("a1")), false, true),
                Some(ThreadId::Channel(1))
            );
            assert_eq!(
                step_thread(&mixed, Some(&ThreadId::Channel(1)), false, true),
                Some(contact("a1"))
            );
        }

        #[test]
        fn should_select_nth_visible_thread_skipping_archived() {
            assert_eq!(nth_thread(&[], 0), None);

            let threads = vec![
                summary(contact("a1"), 1, false),
                summary(ThreadId::Channel(0), 0, false),
                summary(contact("b2"), 2, true),
                summary(contact("c3"), 0, false),
            ];

            assert_eq!(nth_thread(&threads, 0), Some(ThreadId::Channel(0)));
            assert_eq!(nth_thread(&threads, 1), Some(contact("a1")));
            assert_eq!(nth_thread(&threads, 2), Some(contact("c3")));
            assert_eq!(nth_thread(&threads, 3), None);
        }
    }

    mod palette_and_perf_shell {
        use super::*;

        fn sample_entry(limit: u32) -> ChatCacheEntry {
            ChatCacheEntry {
                messages: Arc::new(Vec::new()),
                has_older: false,
                message_inserts_rev: 1,
                message_statuses_rev: 2,
                channels_rev: 3,
                limit,
                header: Some((
                    ChatCacheHeader {
                        title: format!("Title {limit}"),
                        detail: None,
                        channel_slot: Some(0),
                        channel_kind: Some("Public"),
                    },
                    3,
                )),
            }
        }

        #[test]
        fn chat_cache_lru_promotes_updates_in_place_and_evicts_at_capacity() {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let boot = Boot {
                store: Store::open_memory().unwrap(),
                config: Config::default(),
                fake: Some(fixtures::demo_radio()),
                hooks: Hooks::default(),
                runtime: runtime.handle().clone(),
                theme: None,
            };
            let ui = Ui::new(&boot);

            // Empty key works safely and updates in place without duplicating.
            ui.put_chat(String::new(), sample_entry(10));
            ui.put_chat(String::new(), sample_entry(20));
            assert_eq!(ui.chat_cache.borrow().len(), 1);
            assert_eq!(ui.cached_chat("").unwrap().limit, 20);

            // Fill to capacity (8 entries total: "" + k1..=k7).
            for i in 1..=7 {
                ui.put_chat(format!("k{i}"), sample_entry(i));
            }

            assert_eq!(ui.chat_cache.borrow().len(), CHAT_CACHE_CAPACITY);

            // Accessing "" promotes it to MRU so k1 becomes the LRU victim.
            assert_eq!(ui.cached_chat("").unwrap().limit, 20);

            // Updating an existing key in place keeps length at 8 and updates value.
            ui.put_chat("k2".to_string(), sample_entry(200));
            assert_eq!(ui.chat_cache.borrow().len(), CHAT_CACHE_CAPACITY);
            assert_eq!(ui.cached_chat("k2").unwrap().limit, 200);

            // 9th distinct key evicts the LRU entry ("k1"), never exceeding capacity 8.
            ui.put_chat("k8".to_string(), sample_entry(8));
            assert_eq!(ui.chat_cache.borrow().len(), CHAT_CACHE_CAPACITY);
            assert!(
                ui.cached_chat("k1").is_none(),
                "LRU entry k1 must be evicted on 9th distinct insert"
            );
            assert!(
                ui.cached_chat("").is_some(),
                "promoted empty key must survive"
            );
            assert_eq!(ui.cached_chat("k8").unwrap().limit, 8);
        }

        #[test]
        fn drain_update_batch_coalesces_burst_updates() {
            let (tx, mut rx) = tokio::sync::broadcast::channel(32);

            tx.send(Update::StoreChanged).unwrap();
            tx.send(Update::StoreChanged).unwrap();
            tx.send(Update::State(ConnState::Connecting)).unwrap();
            tx.send(Update::StoreChanged).unwrap();
            tx.send(Update::Notice("first".into())).unwrap();
            tx.send(Update::State(ConnState::Disconnected)).unwrap();
            tx.send(Update::Notice("second".into())).unwrap();

            let first = rx.try_recv().map_err(|_| RecvError::Closed);
            let (batch, closed) = drain_update_batch(&mut rx, first);

            assert!(!closed);
            assert!(batch.store_changed);
            assert_eq!(batch.state, Some(ConnState::Disconnected));
            assert_eq!(batch.notice.as_deref(), Some("second"));
            assert!(
                matches!(rx.try_recv(), Err(TryRecvError::Empty)),
                "burst must be completely drained in one batch"
            );
        }
    }
}
