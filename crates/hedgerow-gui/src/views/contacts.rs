//! The contact list: search, kind filter, per-contact actions, and the
//! import and export dialogs.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, RenderOnce,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, Theme as KitTheme,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState, Textarea, TextareaState},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::model::{Contact, ContactKind, ThreadId};
use hedgerow_core::session::{Command, Guard};

use crate::app::{Close, Ui, connected_node};
use crate::format;
use crate::views::{
    self,
    confirm::{ConfirmProps, Pending},
    input::{Ownership, ValueSync},
    layers::{LayerStack, PRIORITY_EXPORT, PRIORITY_IMPORT, PRIORITY_REMOVE_CONTACT},
};

const ACTIONS_WIDTH: Pixels = px(240.);
const TABLE_MIN_WIDTH: Pixels = px(744.);

/// Upper bound at which `meshcore-rs` 0.2.0 saturates `max_contacts`.
///
/// Values `>= MAX_CONTACTS_SATURATED` are lower bounds (`≥255`), not exact
/// table capacities, so capacity warnings stay hidden for them.
pub(crate) const MAX_CONTACTS_SATURATED: u32 = 255;

/// Warning threshold reached by the radio's contact table when its exact
/// capacity is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapacityStatus {
    /// At least 90% of the radio's exact contact slots are occupied.
    NearFull,
    /// All of the radio's exact contact slots are occupied.
    Full,
}

/// Evaluates contact-table capacity for `count` stored contacts against the
/// radio's reported `max` capacity.
///
/// Returns `None` when `max` is unknown, zero, or saturated
/// (`>= MAX_CONTACTS_SATURATED`).
pub(crate) fn capacity_status(count: usize, max: Option<u32>) -> Option<CapacityStatus> {
    let max = max?;

    if max == 0 || max >= MAX_CONTACTS_SATURATED {
        return None;
    }

    let max = max as usize;

    if count >= max {
        Some(CapacityStatus::Full)
    } else if count.saturating_mul(10) >= max.saturating_mul(9) {
        Some(CapacityStatus::NearFull)
    } else {
        None
    }
}

/// Sortable columns of the contacts table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortColumn {
    /// Contact role label (`Chat`, `Repeater`, `Room`, `Sensor`, `Other`).
    Kind,
    /// Contact display name (case-insensitive).
    Name,
    /// Route hop count (`Direct`, `1 hop`, …, `Flood`).
    Path,
    /// Last advert timestamp (`0` / never heard first in ascending order).
    Heard,
}

/// Sort direction for the active contacts column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortDir {
    /// Smallest / earliest / A-to-Z first.
    Asc,
    /// Largest / newest / Z-to-A first.
    Desc,
}

impl SortDir {
    /// Returns the opposite direction.
    fn flip(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }

    /// Suffix arrow shown on the active column header.
    fn arrow(self) -> &'static str {
        match self {
            SortDir::Asc => " ↑",
            SortDir::Desc => " ↓",
        }
    }
}

/// Cache key for filtered, sorted contacts:
/// `(node, contacts_revision, query, kind, sort_col, sort_dir)`.
type ContactsCacheKey = (
    Option<String>,
    u64,
    String,
    Option<ContactKind>,
    SortColumn,
    SortDir,
);

/// Cache key for the pre-indexed contacts snapshot: `(node, contacts_revision)`.
type ContactsIndexKey = (Option<String>, u64);

/// Pre-indexed contact avoiding per-contact lowercasing and path-rank
/// recomputation during search typing and column sort toggles.
pub(crate) struct IndexedContact {
    /// Stored contact record.
    pub(crate) contact: Contact,
    /// Trimmed lowercase name for case-insensitive filtering and tie-breaking.
    pub(crate) lower_name: String,
    /// Lowercase public key for prefix filtering.
    pub(crate) lower_key: String,
    /// Unsigned route sort rank (`0` = Direct, `1..` = hops, `u8::MAX` = Flood).
    pub(crate) path_rank: u8,
}

#[cfg(test)]
thread_local! {
    /// Count of SQLite reads and full pre-index rebuilds performed by [`Contacts`]
    /// on the current test thread.
    static TEST_INDEX_REBUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Count of [`Contacts::refresh_cache`] filter/sort misses on the current test thread.
    static TEST_CACHE_MISSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Returns how many times [`Contacts`] rebuilt its pre-indexed contact vector
/// on the current test thread.
#[cfg(test)]
pub(crate) fn test_index_rebuilds() -> u64 {
    TEST_INDEX_REBUILDS.with(std::cell::Cell::get)
}

/// Returns how many times [`Contacts::refresh_cache`] missed its filter/sort
/// cache key on the current test thread.
#[cfg(test)]
pub(crate) fn test_cache_misses() -> u64 {
    TEST_CACHE_MISSES.with(std::cell::Cell::get)
}

/// The filter chips, in display order.
const KIND_CHIPS: [(Option<ContactKind>, &str); 5] = [
    (None, "All"),
    (Some(ContactKind::Chat), "Chat"),
    (Some(ContactKind::Repeater), "Repeater"),
    (Some(ContactKind::Room), "Room"),
    (Some(ContactKind::Sensor), "Sensor"),
];

/// Semantic accent hue for a contact kind pill or active filter chip, or `None`
/// for unknown [`ContactKind::Other`] values (rendered muted).
fn kind_accent(kind: ContactKind, theme: &KitTheme) -> Option<Hsla> {
    match kind {
        ContactKind::Chat => Some(theme.blue),
        ContactKind::Repeater => Some(theme.green),
        ContactKind::Room => Some(theme.magenta),
        ContactKind::Sensor => Some(theme.yellow),
        ContactKind::Other(_) => None,
    }
}

/// Counts `[All, Chat, Repeater, Room, Sensor]` in a single pass with zero
/// clones. Unknown [`ContactKind::Other`] contacts increment only `All`.
fn count_by_kind(contacts: &[Contact]) -> [usize; 5] {
    let mut counts = [0usize; 5];

    for contact in contacts {
        counts[0] += 1;

        match contact.kind {
            ContactKind::Chat => counts[1] += 1,
            ContactKind::Repeater => counts[2] += 1,
            ContactKind::Room => counts[3] += 1,
            ContactKind::Sensor => counts[4] += 1,
            ContactKind::Other(_) => {}
        }
    }

    counts
}

/// Maps `path_len` into an unsigned sort rank so `Direct (0) < 1 hop (1) < …`
/// and unknown/flood routes (`< 0`) sort last (`u8::MAX`).
fn path_rank(path_len: i8) -> u8 {
    if path_len < 0 {
        u8::MAX
    } else {
        path_len as u8
    }
}

/// Pre-indexes `contacts` once per `(node, contacts_revision)` so subsequent
/// search keystrokes and sort toggles perform zero per-contact lowercasing.
pub(crate) fn index_contacts(contacts: Vec<Contact>) -> Vec<IndexedContact> {
    contacts
        .into_iter()
        .map(|contact| {
            let lower_name = contact.name.trim().to_lowercase();
            let lower_key = contact.public_key.to_lowercase();
            let rank = path_rank(contact.path_len);

            IndexedContact {
                contact,
                lower_name,
                lower_key,
                path_rank: rank,
            }
        })
        .collect()
}

/// Filters and sorts indices into `indexed` with a deterministic total order:
/// primary column `col` in direction `dir`, breaking ties by trimmed lowercase
/// name ascending and then `public_key` ascending, with zero per-contact
/// string allocations.
fn filter_and_sort_indexed(
    indexed: &[IndexedContact],
    query: &str,
    kind: Option<ContactKind>,
    col: SortColumn,
    dir: SortDir,
) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let mut out: Vec<usize> = indexed
        .iter()
        .enumerate()
        .filter(|(_, item)| kind.is_none_or(|k| item.contact.kind == k))
        .filter(|(_, item)| {
            query.is_empty()
                || item.lower_name.contains(&query)
                || item.lower_key.starts_with(&query)
        })
        .map(|(ix, _)| ix)
        .collect();

    out.sort_by(|&a, &b| {
        let ia = &indexed[a];
        let ib = &indexed[b];
        let primary = match (col, dir) {
            (SortColumn::Kind, SortDir::Asc) => {
                ia.contact.kind.label().cmp(ib.contact.kind.label())
            }
            (SortColumn::Kind, SortDir::Desc) => {
                ib.contact.kind.label().cmp(ia.contact.kind.label())
            }
            (SortColumn::Name, SortDir::Asc) => ia.lower_name.cmp(&ib.lower_name),
            (SortColumn::Name, SortDir::Desc) => ib.lower_name.cmp(&ia.lower_name),
            (SortColumn::Path, SortDir::Asc) => ia.path_rank.cmp(&ib.path_rank),
            (SortColumn::Path, SortDir::Desc) => ib.path_rank.cmp(&ia.path_rank),
            (SortColumn::Heard, SortDir::Asc) => {
                ia.contact.last_advert.cmp(&ib.contact.last_advert)
            }
            (SortColumn::Heard, SortDir::Desc) => {
                ib.contact.last_advert.cmp(&ia.contact.last_advert)
            }
        };

        primary
            .then_with(|| ia.lower_name.cmp(&ib.lower_name))
            .then_with(|| ia.contact.public_key.cmp(&ib.contact.public_key))
    });

    out
}

/// Reference sort used by unit tests to verify equivalence with
/// [`filter_and_sort_indexed`].
#[cfg(test)]
fn sort_contacts(contacts: &mut [Contact], col: SortColumn, dir: SortDir) {
    use std::cmp::Reverse;

    let norm_name = |c: &Contact| c.name.trim().to_lowercase();

    match (col, dir) {
        (SortColumn::Kind, SortDir::Asc) => {
            contacts.sort_by_cached_key(|c| (c.kind.label(), norm_name(c), c.public_key.clone()));
        }
        (SortColumn::Kind, SortDir::Desc) => {
            contacts.sort_by_cached_key(|c| {
                (Reverse(c.kind.label()), norm_name(c), c.public_key.clone())
            });
        }
        (SortColumn::Name, SortDir::Asc) => {
            contacts.sort_by_cached_key(|c| (norm_name(c), c.public_key.clone()));
        }
        (SortColumn::Name, SortDir::Desc) => {
            contacts.sort_by_cached_key(|c| (Reverse(norm_name(c)), c.public_key.clone()));
        }
        (SortColumn::Path, SortDir::Asc) => {
            contacts.sort_by_cached_key(|c| {
                (path_rank(c.path_len), norm_name(c), c.public_key.clone())
            });
        }
        (SortColumn::Path, SortDir::Desc) => {
            contacts.sort_by_cached_key(|c| {
                (
                    Reverse(path_rank(c.path_len)),
                    norm_name(c),
                    c.public_key.clone(),
                )
            });
        }
        (SortColumn::Heard, SortDir::Asc) => {
            contacts.sort_by_cached_key(|c| (c.last_advert, norm_name(c), c.public_key.clone()));
        }
        (SortColumn::Heard, SortDir::Desc) => {
            contacts.sort_by_cached_key(|c| {
                (Reverse(c.last_advert), norm_name(c), c.public_key.clone())
            });
        }
    }
}

/// The tooltip of a button that needs a connected session, `None` when it
/// has one.
fn needs_connection(connected: bool) -> Option<&'static str> {
    if connected {
        None
    } else {
        Some("Not connected")
    }
}

/// The header's detail line: how many contacts the filters leave of `total`.
fn contact_count(shown: usize, total: usize) -> String {
    match (shown, total) {
        (_, 1) if shown == total => "1 contact".to_string(),
        (s, t) if s == t => format!("{t} contacts"),
        (s, t) => format!("{s} of {t} contacts"),
    }
}

/// Reference filter used by unit tests to verify equivalence with
/// [`filter_and_sort_indexed`].
#[cfg(test)]
fn filter_contacts(contacts: &[Contact], query: &str, kind: Option<ContactKind>) -> Vec<Contact> {
    let query = query.trim().to_lowercase();

    contacts
        .iter()
        .filter(|c| kind.is_none_or(|k| c.kind == k))
        .filter(|c| {
            query.is_empty()
                || c.name.to_lowercase().contains(&query)
                || c.public_key.to_lowercase().starts_with(&query)
        })
        .cloned()
        .collect()
}

/// Callback invoked when a contact row's Remove button is clicked.
type RemoveCallback = Rc<dyn Fn(String, Contact, &mut Window, &mut App)>;

/// Callback invoked when the import dialog closes.
type CloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// The Contacts view entity: owns the search field, active kind filter,
/// sort state, revision-keyed contact cache, virtualized scroll handle, import
/// dialog, and pending contact removal confirmation.
pub struct Contacts {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the shell focus net.
    layers: LayerStack,
    /// Shell root focus handle restored when a dialog closes.
    shell_focus: FocusHandle,
    /// Current contact search filter text.
    query: String,
    /// Single-line search input state.
    search_input: Entity<InputState>,
    /// Sync handle for programmatic clears of `search_input`.
    search_sync: ValueSync,
    /// Selected contact kind filter, or `None` for all kinds.
    kind: Option<ContactKind>,
    /// Active sort column.
    sort_col: SortColumn,
    /// Active sort direction.
    sort_dir: SortDir,
    /// `(node, contacts_revision)` that populated `indexed`, `total`, and `kind_counts`.
    index_key: Option<ContactsIndexKey>,
    /// Pre-indexed contacts for `index_key`.
    indexed: Vec<IndexedContact>,
    /// Inputs that populated `visible`.
    cache_key: Option<ContactsCacheKey>,
    /// Total number of contacts stored for the current node.
    total: usize,
    /// Single-pass counts `[All, Chat, Repeater, Room, Sensor]` for the node.
    kind_counts: [usize; 5],
    /// Filtered and sorted indices into `indexed` backing the virtualized list.
    visible: Vec<usize>,
    /// Pending import dialog binding, cleared if the session leaves its radio.
    importing: Option<Pending<()>>,
    /// Mounted import dialog view entity while `importing` is `Some`.
    import_dialog: Option<Entity<ImportDialog>>,
    /// Pending contact removal confirmation, cleared if the session leaves its
    /// radio.
    removing: Option<Pending<Contact>>,
    /// Focus handle for the active removal confirmation, dropped when closed.
    remove_focus: Option<FocusHandle>,
    /// Scroll handle for the virtualized contacts list.
    scroll: UniformListScrollHandle,
    /// Entity and input subscriptions kept alive with this view.
    _subscriptions: Vec<Subscription>,
}

impl Contacts {
    /// Creates a fresh Contacts view entity, wiring the search field through
    /// [`views::input::observe_value`] and observing [`Ui`] for connection
    /// changes.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Contacts {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search by name or key"));
        let observe_ui = cx.observe_in(&ui, window, |this, ui, window, cx| {
            let state = ui.read(cx).state.clone();
            let mut closed_layer = false;

            if this
                .importing
                .as_ref()
                .is_some_and(|pending| !pending.is_current(&state))
            {
                this.importing = None;

                if let Some(dialog) = this.import_dialog.take() {
                    this.layers.remove(dialog.read(cx).focus_handle());
                }

                closed_layer = true;
            }

            if this
                .removing
                .as_ref()
                .is_some_and(|pending| !pending.is_current(&state))
            {
                this.removing = None;

                if let Some(handle) = this.remove_focus.take() {
                    this.layers.remove(&handle);
                }

                closed_layer = true;
            }

            if closed_layer {
                this.layers.apply_net(&this.shell_focus, window, cx);
            }

            cx.notify();
        });
        let (search_sync, search_subs) = views::input::observe_value(
            &search_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.query = value;
                cx.notify();
            },
        );
        let mut subscriptions = vec![observe_ui];

        subscriptions.extend(search_subs);

        Contacts {
            ui,
            layers,
            shell_focus,
            query: String::new(),
            search_input,
            search_sync,
            kind: None,
            sort_col: SortColumn::Name,
            sort_dir: SortDir::Asc,
            index_key: None,
            indexed: Vec::new(),
            cache_key: None,
            total: 0,
            kind_counts: [0; 5],
            visible: Vec::new(),
            importing: None,
            import_dialog: None,
            removing: None,
            remove_focus: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Recomputes cached kind counts and filtered, sorted rows only when the
    /// node, contacts domain revision, filter query/kind, or sort order
    /// changed. Re-indexing from SQLite happens only when `(node, contacts_rev)`
    /// changes.
    fn refresh_cache(&mut self, ui: &Ui) {
        let contacts_rev = ui.store_revisions().contacts;
        let hit = self.cache_key.as_ref().is_some_and(
            |(c_node, c_rev, c_query, c_kind, c_col, c_dir)| {
                *c_node == ui.node
                    && *c_rev == contacts_rev
                    && *c_query == self.query
                    && *c_kind == self.kind
                    && *c_col == self.sort_col
                    && *c_dir == self.sort_dir
            },
        );

        if hit {
            return;
        }

        #[cfg(test)]
        TEST_CACHE_MISSES.with(|c| c.set(c.get() + 1));

        let index_hit = self
            .index_key
            .as_ref()
            .is_some_and(|(i_node, i_rev)| *i_node == ui.node && *i_rev == contacts_rev);

        if !index_hit {
            let all = match &ui.node {
                Some(node) => ui.store.contacts(node).unwrap_or_else(|e| {
                    tracing::warn!("list contacts: {e}");
                    Vec::new()
                }),
                None => Vec::new(),
            };

            self.total = all.len();
            self.kind_counts = count_by_kind(&all);
            self.indexed = index_contacts(all);
            self.index_key = Some((ui.node.clone(), contacts_rev));

            #[cfg(test)]
            TEST_INDEX_REBUILDS.with(|c| c.set(c.get() + 1));
        }

        self.visible = filter_and_sort_indexed(
            &self.indexed,
            &self.query,
            self.kind,
            self.sort_col,
            self.sort_dir,
        );
        self.cache_key = Some((
            ui.node.clone(),
            contacts_rev,
            self.query.clone(),
            self.kind,
            self.sort_col,
            self.sort_dir,
        ));
    }

    /// Selects `col` ascending, or flips the direction when already sorting by
    /// `col`.
    fn toggle_sort(&mut self, col: SortColumn, cx: &mut Context<Self>) {
        if self.sort_col == col {
            self.sort_dir = self.sort_dir.flip();
        } else {
            self.sort_col = col;
            self.sort_dir = SortDir::Asc;
        }

        cx.notify();
    }

    /// Renders a clickable column header button that sorts by `col` and shows
    /// the direction arrow when active.
    fn sort_header(
        &self,
        id: &'static str,
        label: &'static str,
        col: SortColumn,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.sort_col == col;
        let text = if active {
            format!("{label}{}", self.sort_dir.arrow())
        } else {
            label.to_string()
        };
        let theme = cx.theme();
        let color = if active {
            theme.foreground
        } else {
            theme.muted_foreground
        };

        views::labelled(
            Button::new(id)
                .text()
                .xsmall()
                .text_size(views::TEXT_EYEBROW)
                .text_color(color)
                .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
                .label(text.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_sort(col, cx);
                })),
            text,
        )
    }

    /// Opens the import contact dialog bound to `pending`.
    fn open_import(&mut self, pending: Pending<()>, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().clone();
        let on_close: CloseCallback = Rc::new(move |window, cx| {
            view.update(cx, |this, cx| this.close_import(window, cx));
        });
        let dialog = cx.new(|cx| {
            ImportDialog::new(
                self.ui.clone(),
                self.layers.clone(),
                pending.clone(),
                on_close,
                window,
                cx,
            )
        });

        self.importing = Some(pending);
        self.import_dialog = Some(dialog);
        cx.notify();
    }

    /// Closes the import contact dialog and restores keyboard focus via the
    /// layer stack.
    fn close_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.importing = None;

        if let Some(dialog) = self.import_dialog.take() {
            self.layers.remove(dialog.read(cx).focus_handle());
        }

        self.layers.apply_net(&self.shell_focus, window, cx);
        cx.notify();
    }

    /// Removes any open dialog handles owned by this view from the shared
    /// [`LayerStack`] immediately before dropping the view.
    pub fn clear_layers(&self, cx: &App) {
        if let Some(dialog) = &self.import_dialog {
            self.layers.remove(dialog.read(cx).focus_handle());
        }

        if let Some(handle) = &self.remove_focus {
            self.layers.remove(handle);
        }
    }

    /// Opens the remove-contact confirmation bound to `pending`.
    fn open_remove(
        &mut self,
        pending: Pending<Contact>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.remove_focus.take() {
            self.layers.remove(&old);
        }

        let handle = cx.focus_handle();

        self.layers.push(PRIORITY_REMOVE_CONTACT, handle.clone());
        window.focus(&handle, cx);
        self.removing = Some(pending);
        self.remove_focus = Some(handle);
        cx.notify();
    }

    /// Closes the remove-contact confirmation, drops its focus handle, and
    /// restores focus via the layer stack.
    fn close_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.removing = None;

        if let Some(old) = self.remove_focus.take() {
            self.layers.remove(&old);
        }

        self.layers.apply_net(&self.shell_focus, window, cx);
        cx.notify();
    }
}

impl Drop for Contacts {
    fn drop(&mut self) {
        if let Some(handle) = self.remove_focus.take() {
            self.layers.remove(&handle);
        }
    }
}

impl Render for Contacts {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(handle) = &self.remove_focus {
            self.layers.push(PRIORITY_REMOVE_CONTACT, handle.clone());
        }

        let (node, now, max_contacts) = {
            let ui_handle = self.ui.clone();
            let ui = ui_handle.read(cx);

            // The radio these buttons were drawn for; the session refuses a
            // command whose radio has changed since.
            let node = connected_node(&ui.state);
            let max_contacts = ui.cached_device().and_then(|d| d.max_contacts);

            self.refresh_cache(ui);

            (node, ui.now, max_contacts)
        };
        let connected = node.is_some();
        let title = needs_connection(connected);
        let total = self.total;
        let shown = self.visible.len();
        let kind_counts = self.kind_counts;
        let detail = contact_count(shown, total);
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let list_active = theme.list_active;
        let capacity_badge = max_contacts.and_then(|max| {
            let status = capacity_status(total, Some(max))?;
            let (label, color) = match status {
                CapacityStatus::Full => (format!("Table full ({total}/{max})"), theme.danger),
                CapacityStatus::NearFull => (format!("Near limit ({total}/{max})"), theme.warning),
            };

            Some((label, color))
        });
        let send = |command: Command| {
            let (ui, node) = (self.ui.clone(), node.clone());

            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(node) = &node {
                    ui.read(cx).send_guarded(node, Guard::Node, command.clone());
                }
            }
        };
        let node_import = node.clone();
        let node_rows = node.clone();
        let view_remove = cx.entity().clone();
        let on_remove: RemoveCallback = Rc::new(move |shown_node, contact, window, cx| {
            view_remove.update(cx, |this, cx| {
                let pending = this
                    .ui
                    .update(cx, |ui, cx| Pending::open(ui, &shown_node, contact, cx));

                if let Some(pending) = pending {
                    this.open_remove(pending, window, cx);
                }
            });
        });
        let remove_layer: Option<AnyElement> =
            if let (Some(pending), Some(focus_handle)) = (&self.removing, &self.remove_focus) {
                let pending_confirm = pending.clone();
                let view_confirm = cx.entity().clone();
                let view_cancel = cx.entity().clone();

                Some(
                    views::confirm::confirm_with_tone(
                        ConfirmProps {
                            scope_id: "layer-remove-contact".into(),
                            priority: PRIORITY_REMOVE_CONTACT,
                            title: "Remove contact".to_string(),
                            lines: vec![format!(
                                "Remove {} from the radio's contacts?",
                                pending.action.name
                            )],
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
                                    if !pending_confirm.is_current(&ui.state) {
                                        ui.show_cancelled(cx);

                                        return;
                                    }

                                    pending_confirm.send(
                                        ui,
                                        Guard::Node,
                                        Command::RemoveContact(
                                            pending_confirm.action.public_key.clone(),
                                        ),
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
        let empty = shown == 0;
        let empty_text = if total == 0 {
            "No contacts yet"
        } else {
            "No contacts match"
        };

        div()
            .id("contacts")
            .test_support()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Close, window, cx| {
                if this.importing.is_none() && this.removing.is_none() && !this.query.is_empty() {
                    this.query.clear();
                    this.search_sync
                        .set_value(&this.search_input, String::new(), window, cx);
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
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
                                    .text_size(views::TEXT_TITLE)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(views::text("Contacts")),
                            )
                            .child(
                                div()
                                    .text_size(views::TEXT_CAPTION)
                                    .text_color(muted)
                                    .truncate()
                                    .child(views::text(detail)),
                            ),
                    )
                    .when_some(capacity_badge, |d, (label, color)| {
                        let pill = format::pill_colors(color, bg);

                        d.child(
                            div()
                                .id("contacts-capacity")
                                .test_support()
                                .flex_none()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(pill.bg)
                                .border_1()
                                .border_color(pill.border)
                                .text_size(views::TEXT_CAPTION)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pill.fg)
                                .child(views::text(label)),
                        )
                    }),
            )
            .child(
                div()
                    .id("contacts-toolbar")
                    .test_support()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .px(views::GUTTER)
                    .py(px(12.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Input::new(&self.search_input)
                                    .id("contact-search")
                                    .aria_label("Search by name or key")
                                    .w(px(240.)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(2.))
                                    .p(px(2.))
                                    .rounded(views::RADIUS_CONTROL)
                                    .bg(theme.sidebar)
                                    .children(KIND_CHIPS.into_iter().enumerate().map(
                                        |(ix, (chip, label))| {
                                            let active = self.kind == chip;
                                            let count = kind_counts[ix];
                                            let count_color = if active {
                                                crate::theme::ensure_contrast(
                                                    muted,
                                                    list_active,
                                                    4.5,
                                                )
                                            } else {
                                                muted
                                            };

                                            Button::new(views::keyed_id("kind-chip", label))
                                                .ghost()
                                                .small()
                                                .h(px(24.))
                                                .rounded(px(6.))
                                                .selected(active)
                                                .toggled(active)
                                                .when(active, |b| b.bg(list_active))
                                                .accessibility_label(label)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.kind = chip;
                                                    cx.notify();
                                                }))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .child(views::text(label))
                                                        .child(
                                                            div()
                                                                .text_size(views::TEXT_EYEBROW)
                                                                .text_color(count_color)
                                                                .child(views::text(
                                                                    count.to_string(),
                                                                )),
                                                        ),
                                                )
                                        },
                                    )),
                            ),
                    )
                    .child(views::labelled(
                        Button::new("contact-import")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Import…")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(node) = &node_import {
                                    let pending = this
                                        .ui
                                        .update(cx, |ui, cx| Pending::open(ui, node, (), cx));

                                    if let Some(pending) = pending {
                                        this.open_import(pending, window, cx);
                                    }
                                }
                            })),
                        "Import…",
                    ))
                    .child(views::labelled(
                        Button::new("contact-share-self")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Share my contact")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(send(Command::ExportContact(None))),
                        "Share my contact",
                    ))
                    .child(views::labelled(
                        Button::new("contact-advert")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Advert")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(send(Command::SendAdvert { flood: false })),
                        "Advert",
                    ))
                    .child(views::labelled(
                        Button::new("contact-flood-advert")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Flood advert")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(send(Command::SendAdvert { flood: true })),
                        "Flood advert",
                    ))
                    .child(views::labelled(
                        Button::new("contact-refresh")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Refresh")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(send(Command::Refresh)),
                        "Refresh",
                    )),
            )
            .child(
                div()
                    .id("contacts-scroll")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .px(views::GUTTER)
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .when(empty, |d| {
                        let empty_bg = theme.secondary;

                        d.child(
                            div()
                                .id("contacts-empty")
                                .test_support()
                                .m_auto()
                                .p(px(24.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(10.))
                                .text_color(muted)
                                .child(
                                    div()
                                        .size(px(44.))
                                        .rounded_full()
                                        .bg(empty_bg)
                                        .border_1()
                                        .border_color(border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            views::extra_icon(AssetIconName::Users)
                                                .with_size(px(20.))
                                                .text_color(muted),
                                        ),
                                )
                                .child(views::text(empty_text)),
                        )
                    })
                    .when(!empty, |d| {
                        d.child(
                            div()
                                .id("contacts-table-head")
                                .test_support()
                                .min_w(TABLE_MIN_WIDTH)
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .px(px(8.))
                                .min_h(views::ROW_H)
                                .bg(bg)
                                .border_b_1()
                                .border_color(border)
                                .text_size(views::TEXT_EYEBROW)
                                .text_color(muted)
                                .child(div().w(px(76.)).flex_none().flex().items_center().child(
                                    self.sort_header("sort-kind", "Kind", SortColumn::Kind, cx),
                                ))
                                .child(div().flex_1().min_w(px(120.)).flex().items_center().child(
                                    self.sort_header("sort-name", "Name", SortColumn::Name, cx),
                                ))
                                .child(div().w(px(110.)).flex_none().child(views::text("Key")))
                                .child(div().w(px(68.)).flex_none().flex().justify_end().child(
                                    self.sort_header("sort-path", "Path", SortColumn::Path, cx),
                                ))
                                .child(div().w(px(70.)).flex_none().flex().justify_end().child(
                                    self.sort_header("sort-heard", "Heard", SortColumn::Heard, cx),
                                ))
                                .child(div().flex_none().w(ACTIONS_WIDTH)),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w(TABLE_MIN_WIDTH)
                                .min_h_0()
                                .child(
                                    gpui_kit::uniform_list(
                                        "contacts-list",
                                        shown,
                                        cx.processor(
                                            move |this, range: Range<usize>, _window, _cx| {
                                                range
                                                    .filter_map(|ix| {
                                                        this.visible
                                                            .get(ix)
                                                            .and_then(|&idx| this.indexed.get(idx))
                                                            .map(|entry| ContactRow {
                                                                ui: this.ui.clone(),
                                                                contact: entry.contact.clone(),
                                                                now,
                                                                node: node_rows.clone(),
                                                                on_remove: Rc::clone(&on_remove),
                                                            })
                                                    })
                                                    .collect()
                                            },
                                        ),
                                    )
                                    .track_scroll(&self.scroll)
                                    .size_full(),
                                )
                                .vertical_scrollbar(&self.scroll),
                        )
                    })
                    .overflow_x_scrollbar(),
            )
            .when_some(self.import_dialog.clone(), |d, dialog| d.child(dialog))
            .when_some(remove_layer, |d, layer| d.child(layer))
    }
}

/// One contact and its actions.
#[derive(IntoElement)]
struct ContactRow {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Contact displayed in this row.
    contact: Contact,
    /// Current unix timestamp used to format `last_advert`.
    now: i64,
    /// Connected radio node id captured when this row was rendered.
    node: Option<String>,
    /// Callback invoked when the user clicks Remove.
    on_remove: RemoveCallback,
}

impl RenderOnce for ContactRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ContactRow {
            ui,
            contact,
            now,
            node,
            on_remove,
        } = self;
        let connected = node.is_some();
        let title = needs_connection(connected);
        let heard = match contact.last_advert {
            0 => "never".to_string(),
            ts => format::relative_time(now, i64::from(ts)),
        };
        let prefix = contact.prefix();
        let public_key = contact.public_key.clone();
        let copy_key = public_key.clone();
        let key = public_key.clone();
        let reset_key = public_key.clone();
        let ui_copy = ui.clone();
        let ui_message = ui.clone();
        let ui_share = ui.clone();
        let ui_reset = ui;
        let node_share = node.clone();
        let node_reset = node.clone();
        let node_remove = node;
        let thread = ThreadId::Contact(prefix.clone());
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let hover_bg = theme.list_hover;
        let muted = theme.muted_foreground;
        let muted_surface = theme.muted;
        let mono = theme.mono_font_family.clone();
        let kind_label = contact.kind.label();
        let kind_pill =
            kind_accent(contact.kind, theme).map(|accent| format::pill_colors(accent, bg));
        let path_label = format::path_label(contact.path_len);
        let route_pill = if contact.path_len == 0 {
            Some(format::pill_colors(theme.green, bg))
        } else if contact.path_len > 0 {
            Some(format::pill_colors(theme.cyan, bg))
        } else {
            None
        };
        let no_path = contact.path_len == -1;
        let name = contact.name.clone();
        let removed = contact;

        div()
            .id(views::keyed_id("contact-row", public_key.clone()))
            .test_support()
            .w_full()
            .h(views::ROW_H)
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .border_b_1()
            .border_color(border)
            .hover(move |s| s.bg(hover_bg))
            .child(div().w(px(76.)).flex_none().flex().items_center().child(
                if let Some(pill) = kind_pill {
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(pill.bg)
                        .text_size(views::TEXT_EYEBROW)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pill.fg)
                        .child(views::text(kind_label))
                } else {
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(muted_surface)
                        .text_size(views::TEXT_EYEBROW)
                        .text_color(muted)
                        .child(views::text(kind_label))
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(views::text(name)),
            )
            .child(
                div()
                    .w(px(110.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(views::labelled(
                        Button::new(views::keyed_id("contact-key", public_key.clone()))
                            .text()
                            .xsmall()
                            .font_family(mono)
                            .text_size(views::TEXT_CAPTION)
                            .text_color(muted)
                            .tooltip("Copy public key")
                            .label(prefix.clone())
                            .on_click(move |_, _, cx| {
                                ui_copy.update(cx, |ui, cx| ui.copy(&copy_key, cx));
                            }),
                        prefix,
                    )),
            )
            .child(
                div()
                    .w(px(68.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .items_center()
                    .child(if let Some(pill) = route_pill {
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(pill.bg)
                            .text_size(views::TEXT_EYEBROW)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pill.fg)
                            .child(views::text(path_label))
                    } else {
                        div()
                            .text_size(views::TEXT_CAPTION)
                            .text_color(muted)
                            .child(views::text(path_label))
                    }),
            )
            .child(
                div()
                    .w(px(70.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .text_size(views::TEXT_CAPTION)
                    .text_color(muted)
                    .child(views::text(heard)),
            )
            .child(
                div()
                    .flex_none()
                    .w(ACTIONS_WIDTH)
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(4.))
                    .child(views::labelled(
                        Button::new(views::keyed_id("contact-message", public_key.clone()))
                            .secondary()
                            .xsmall()
                            .label("Message")
                            .on_click(move |_, _, cx| {
                                ui_message.update(cx, |ui, cx| ui.select(thread.clone(), cx));
                            }),
                        "Message",
                    ))
                    .child(views::labelled(
                        Button::new(views::keyed_id("contact-share", public_key.clone()))
                            .secondary()
                            .xsmall()
                            .label("Share")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(move |_, _, cx| {
                                if let Some(node) = &node_share {
                                    ui_share.read(cx).send_guarded(
                                        node,
                                        Guard::Node,
                                        Command::ExportContact(Some(key.clone())),
                                    );
                                }
                            }),
                        "Share",
                    ))
                    .child(views::labelled(
                        Button::new(views::keyed_id("contact-reset-path", public_key.clone()))
                            .secondary()
                            .xsmall()
                            .label("Reset path")
                            .disabled(!connected || no_path)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(move |_, _, cx| {
                                if let Some(node) = &node_reset {
                                    ui_reset.read(cx).send_guarded(
                                        node,
                                        Guard::Node,
                                        Command::ResetPath(reset_key.clone()),
                                    );
                                }
                            }),
                        "Reset path",
                    ))
                    .child(views::labelled(
                        Button::new(views::keyed_id("contact-remove", public_key))
                            .danger()
                            .outline()
                            .xsmall()
                            .label("Remove")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(move |_, window, cx| {
                                if let Some(node) = &node_remove {
                                    on_remove(node.clone(), removed.clone(), window, cx);
                                }
                            }),
                        "Remove",
                    )),
            )
    }
}

/// Asks for a `meshcore://` card and sends it to the radio it was opened on;
/// the session validates the card.
struct ImportDialog {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Focus handle for the modal dialog card.
    dialog_focus: FocusHandle,
    /// Pending radio binding captured when the dialog opened.
    pending: Pending<()>,
    /// Single-line input holding the pasted `meshcore://` link.
    uri_input: Entity<InputState>,
    /// Current trimmed-check mirror of `uri_input`, kept in sync by
    /// [`views::input::observe_value`].
    text: String,
    /// Whether the input should take focus on the first render after mount.
    focus_pending: bool,
    /// Callback closing this dialog.
    on_close: CloseCallback,
    /// Entity and input subscriptions kept alive with this dialog.
    _subscriptions: Vec<Subscription>,
}

impl ImportDialog {
    /// Creates an import dialog bound to `pending` and registers its layer.
    fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        pending: Pending<()>,
        on_close: CloseCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ImportDialog {
        let dialog_focus = cx.focus_handle();
        let uri_input = cx.new(|cx| InputState::new(window, cx).placeholder("meshcore://…"));
        let observe_ui = cx.observe(&ui, |_, _, cx| cx.notify());
        let (_, uri_subs) = views::input::observe_value(
            &uri_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.text = value;
                cx.notify();
            },
        );
        let mut subscriptions = vec![observe_ui];

        subscriptions.extend(uri_subs);
        layers.push(PRIORITY_IMPORT, dialog_focus.clone());
        uri_input.update(cx, |input, cx| input.focus(window, cx));

        ImportDialog {
            ui,
            layers,
            dialog_focus,
            pending,
            uri_input,
            text: String::new(),
            focus_pending: true,
            on_close,
            _subscriptions: subscriptions,
        }
    }

    /// Focus handle registered on the shared [`LayerStack`] for this dialog.
    fn focus_handle(&self) -> &FocusHandle {
        &self.dialog_focus
    }
}

impl Drop for ImportDialog {
    fn drop(&mut self) {
        self.layers.remove(&self.dialog_focus);
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.layers.push(PRIORITY_IMPORT, self.dialog_focus.clone());

        if self.focus_pending {
            self.focus_pending = false;

            let uri_input = self.uri_input.clone();
            let layers = self.layers.clone();
            let dialog_focus = self.dialog_focus.clone();

            window.defer(cx, move |window, cx| {
                if layers.top().as_ref() == Some(&dialog_focus) {
                    uri_input.update(cx, |input, cx| input.focus(window, cx));
                }
            });
        }

        let connected = self.pending.is_current(&self.ui.read(cx).state);
        let ready = connected && !self.text.trim().is_empty();
        let title = needs_connection(connected);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let on_cancel = Rc::clone(&self.on_close);
        let on_modal_close = Rc::clone(&self.on_close);
        let on_submit_close = Rc::clone(&self.on_close);
        let ui = self.ui.clone();
        let pending = self.pending.clone();
        let uri_input = self.uri_input.clone();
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
                    .child(div().child(views::text("Paste a meshcore:// contact link.")))
                    .child(
                        Input::new(&self.uri_input)
                            .id("import-uri")
                            .aria_label("Contact link")
                            .small()
                            .w_full()
                            .font_family(mono),
                    ),
            )
            .child(
                div()
                    .id("dialog-buttons")
                    .test_support()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(views::labelled(
                        Button::new("import-cancel")
                            .secondary()
                            .small()
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                on_cancel(window, cx);
                            }),
                        "Cancel",
                    ))
                    .child(views::labelled(
                        Button::new("import-confirm")
                            .primary()
                            .small()
                            .label("Import")
                            .disabled(!ready)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(move |_, window, cx| {
                                let value = uri_input.read(cx).value().to_string();

                                ui.update(cx, |ui, cx| {
                                    if pending.is_current(&ui.state) {
                                        pending.send(
                                            ui,
                                            Guard::Node,
                                            Command::ImportContact(value),
                                        );
                                    } else {
                                        ui.show_cancelled(cx);
                                    }
                                });
                                on_submit_close(window, cx);
                            }),
                        "Import",
                    )),
            );

        views::confirm::modal(
            "layer-import",
            PRIORITY_IMPORT,
            "Import contact".to_string(),
            &self.dialog_focus,
            move |window, cx| on_modal_close(window, cx),
            body,
            cx,
        )
    }
}

/// Shows an exported contact card, set by `Update::Exported`.
pub struct ExportDialog {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Focus handle for the modal dialog card.
    dialog_focus: FocusHandle,
    /// Read-only multi-line view of the exported URI.
    uri_state: Entity<TextareaState>,
    /// Current exported contact URI.
    uri: String,
    /// Subscription updating `uri_state` if `Ui::exported` changes while open.
    _subscription: Subscription,
}

impl ExportDialog {
    /// Creates an export dialog displaying `uri` at priority
    /// [`PRIORITY_EXPORT`].
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        uri: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ExportDialog {
        let dialog_focus = cx.focus_handle();
        let initial = uri.clone();
        let uri_state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .soft_wrap(true)
                .default_value(initial)
        });
        let subscription = cx.observe_in(&ui, window, |this, ui, window, cx| {
            if let Some(next) = ui.read(cx).exported.clone()
                && next != this.uri
            {
                this.uri = next.clone();
                this.uri_state
                    .update(cx, |state, cx| state.set_value(next, window, cx));
                cx.notify();
            }
        });

        layers.push(PRIORITY_EXPORT, dialog_focus.clone());
        window.focus(&dialog_focus, cx);

        ExportDialog {
            ui,
            layers,
            dialog_focus,
            uri_state,
            uri,
            _subscription: subscription,
        }
    }

    /// Focus handle registered on the shared [`LayerStack`] for this dialog.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.dialog_focus
    }
}

impl Drop for ExportDialog {
    fn drop(&mut self) {
        self.layers.remove(&self.dialog_focus);
    }
}

impl Render for ExportDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.layers.push(PRIORITY_EXPORT, self.dialog_focus.clone());

        let copied = self.uri.clone();
        let ui_copy = self.ui.clone();
        let ui_close = self.ui.clone();
        let ui_modal_close = self.ui.clone();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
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
                    .child(div().child(views::text(
                        "Share this link so others can import the contact.",
                    )))
                    .child(
                        div().id("export-uri").test_support().w_full().child(
                            Textarea::new(&self.uri_state)
                                .readonly(true)
                                .aria_label("Contact card")
                                .font_family(mono)
                                .w_full(),
                        ),
                    ),
            )
            .child(
                div()
                    .id("dialog-buttons")
                    .test_support()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(views::labelled(
                        Button::new("export-copy")
                            .secondary()
                            .small()
                            .label("Copy")
                            .on_click(move |_, _, cx| {
                                ui_copy.update(cx, |ui, cx| ui.copy(&copied, cx));
                            }),
                        "Copy",
                    ))
                    .child(views::labelled(
                        Button::new("export-close")
                            .primary()
                            .small()
                            .label("Close")
                            .on_click(move |_, _, cx| {
                                ui_close.update(cx, |ui, cx| {
                                    ui.exported = None;
                                    cx.notify();
                                });
                            }),
                        "Close",
                    )),
            );

        views::confirm::modal(
            "layer-export",
            PRIORITY_EXPORT,
            "Contact card".to_string(),
            &self.dialog_focus,
            move |_, cx| {
                ui_modal_close.update(cx, |ui, cx| {
                    ui.exported = None;
                    cx.notify();
                });
            },
            body,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_count_says_how_many_the_filters_leave() {
        assert_eq!(contact_count(1, 1), "1 contact");
        assert_eq!(contact_count(4, 4), "4 contacts");
        assert_eq!(contact_count(2, 4), "2 of 4 contacts");
    }

    #[test]
    fn count_by_kind_counts_in_one_pass_including_other_and_empty() {
        assert_eq!(count_by_kind(&[]), [0, 0, 0, 0, 0]);

        let list = vec![
            contact("Alice", 'a', ContactKind::Chat),
            contact("Bob", 'b', ContactKind::Chat),
            contact("Hilltop", 'c', ContactKind::Repeater),
            contact("Town", 'd', ContactKind::Room),
            contact("Plaza", 'e', ContactKind::Room),
            contact("Gauge", 'f', ContactKind::Sensor),
            contact("Mystery", '9', ContactKind::Other(99)),
        ];

        assert_eq!(count_by_kind(&list), [7, 2, 1, 2, 1]);
    }

    #[test]
    fn sort_contacts_orders_by_heard_path_kind_and_name() {
        let make = |name: &str, fill: char, kind: ContactKind, path_len: i8, last_advert: u32| {
            let mut c = contact(name, fill, kind);

            c.path_len = path_len;
            c.last_advert = last_advert;
            c
        };
        let fixture = vec![
            make("   ", 'e', ContactKind::Sensor, 2, 300),
            make("charlie", 'd', ContactKind::Chat, 0, 500),
            make("Alpha", 'c', ContactKind::Room, -1, 0),
            make("bravo", 'b', ContactKind::Repeater, 1, 100),
            make("Alpha", 'a', ContactKind::Room, -1, 0),
        ];
        let keys = |list: &[Contact]| -> Vec<char> {
            list.iter()
                .map(|c| c.public_key.chars().next().unwrap())
                .collect()
        };

        let cases = [
            (
                (SortColumn::Name, SortDir::Asc),
                vec!['e', 'a', 'c', 'b', 'd'],
            ),
            (
                (SortColumn::Name, SortDir::Desc),
                vec!['d', 'b', 'a', 'c', 'e'],
            ),
            (
                (SortColumn::Kind, SortDir::Asc),
                vec!['d', 'b', 'a', 'c', 'e'],
            ),
            (
                (SortColumn::Kind, SortDir::Desc),
                vec!['e', 'a', 'c', 'b', 'd'],
            ),
            (
                (SortColumn::Path, SortDir::Asc),
                vec!['d', 'b', 'e', 'a', 'c'],
            ),
            (
                (SortColumn::Path, SortDir::Desc),
                vec!['a', 'c', 'e', 'b', 'd'],
            ),
            (
                (SortColumn::Heard, SortDir::Asc),
                vec!['a', 'c', 'b', 'e', 'd'],
            ),
            (
                (SortColumn::Heard, SortDir::Desc),
                vec!['d', 'e', 'b', 'a', 'c'],
            ),
        ];

        for ((col, dir), expected) in cases {
            let mut list = fixture.clone();

            sort_contacts(&mut list, col, dir);
            assert_eq!(keys(&list), expected, "sort by ({col:?}, {dir:?})");
        }
    }

    #[test]
    fn capacity_status_thresholds() {
        assert_eq!(capacity_status(0, None), None);
        assert_eq!(capacity_status(100, None), None);
        assert_eq!(capacity_status(0, Some(0)), None);
        assert_eq!(capacity_status(10, Some(0)), None);
        assert_eq!(capacity_status(255, Some(255)), None);
        assert_eq!(capacity_status(300, Some(255)), None);
        assert_eq!(capacity_status(300, Some(256)), None);

        assert_eq!(capacity_status(89, Some(100)), None);
        assert_eq!(
            capacity_status(90, Some(100)),
            Some(CapacityStatus::NearFull)
        );
        assert_eq!(
            capacity_status(99, Some(100)),
            Some(CapacityStatus::NearFull)
        );
        assert_eq!(capacity_status(100, Some(100)), Some(CapacityStatus::Full));
        assert_eq!(capacity_status(105, Some(100)), Some(CapacityStatus::Full));
        assert_eq!(capacity_status(5, Some(6)), None);
        assert_eq!(capacity_status(6, Some(6)), Some(CapacityStatus::Full));
    }

    /// A contact whose key is `fill` followed by 63 `1`s.
    fn contact(name: &str, fill: char, kind: ContactKind) -> Contact {
        Contact {
            public_key: format!("{fill}{}", "1".repeat(63)),
            name: name.to_string(),
            kind,
            path_len: -1,
            last_advert: 0,
            lat: 0,
            lon: 0,
            last_modified: 0,
        }
    }

    /// Alice (chat, `a…`), Hilltop RPT (repeater, `b…`), Town Room (room, `c…`).
    fn sample() -> Vec<Contact> {
        vec![
            contact("Alice", 'a', ContactKind::Chat),
            contact("Hilltop RPT", 'b', ContactKind::Repeater),
            contact("Town Room", 'c', ContactKind::Room),
        ]
    }

    /// The names of `contacts`.
    fn names(contacts: &[Contact]) -> Vec<&str> {
        contacts.iter().map(|c| c.name.as_str()).collect()
    }

    mod filter_contacts {
        use super::*;

        #[test]
        fn should_keep_everything_for_an_empty_query_and_no_kind() {
            assert_eq!(filter_contacts(&sample(), "", None).len(), 3);
        }

        #[test]
        fn should_match_the_name_ignoring_case() {
            let found = filter_contacts(&sample(), "hILL", None);

            assert_eq!(names(&found), ["Hilltop RPT"]);
        }

        #[test]
        fn should_match_the_start_of_the_key() {
            let found = filter_contacts(&sample(), "C11", None);

            assert_eq!(names(&found), ["Town Room"]);
        }

        #[test]
        fn should_not_match_a_key_fragment_in_the_middle() {
            assert!(filter_contacts(&sample(), "11", None).is_empty());
        }

        #[test]
        fn should_keep_only_the_chosen_kind() {
            let found = filter_contacts(&sample(), "", Some(ContactKind::Repeater));

            assert_eq!(names(&found), ["Hilltop RPT"]);
        }

        #[test]
        fn should_apply_the_query_and_the_kind_together() {
            let found = filter_contacts(&sample(), "alice", Some(ContactKind::Room));

            assert!(found.is_empty(), "{found:?}");
        }
    }

    mod sidebar_contacts_search_settings_craft {
        use super::*;

        #[test]
        fn preindexed_filter_and_sort_matches_reference_across_edge_cases() {
            let make =
                |name: &str, fill: char, kind: ContactKind, path_len: i8, last_advert: u32| {
                    let mut c = contact(name, fill, kind);

                    c.path_len = path_len;
                    c.last_advert = last_advert;
                    c
                };
            let fixture = vec![
                make("", '0', ContactKind::Chat, -1, 0),
                make("   ", 'e', ContactKind::Sensor, 2, 300),
                make("  Alice  ", 'a', ContactKind::Chat, 0, 500),
                make("ALICE", 'f', ContactKind::Chat, 0, 500),
                make("alice", 'b', ContactKind::Repeater, 1, 100),
                make("BoB", 'c', ContactKind::Room, -1, 0),
                make("Hilltop RPT", 'd', ContactKind::Other(7), 3, 250),
            ];
            let indexed = index_contacts(fixture.clone());
            let queries = ["", "   ", "ali", "ALI", "  bob  ", "c11", "11", "zzz"];
            let kinds = [
                None,
                Some(ContactKind::Chat),
                Some(ContactKind::Repeater),
                Some(ContactKind::Room),
                Some(ContactKind::Sensor),
                Some(ContactKind::Other(7)),
            ];
            let cols = [
                SortColumn::Kind,
                SortColumn::Name,
                SortColumn::Path,
                SortColumn::Heard,
            ];
            let dirs = [SortDir::Asc, SortDir::Desc];

            for query in queries {
                for kind in kinds {
                    for col in cols {
                        for dir in dirs {
                            let mut expected = filter_contacts(&fixture, query, kind);

                            sort_contacts(&mut expected, col, dir);

                            let actual: Vec<Contact> =
                                filter_and_sort_indexed(&indexed, query, kind, col, dir)
                                    .into_iter()
                                    .map(|ix| indexed[ix].contact.clone())
                                    .collect();

                            assert_eq!(
                                actual, expected,
                                "mismatch for query={query:?} kind={kind:?} col={col:?} dir={dir:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
