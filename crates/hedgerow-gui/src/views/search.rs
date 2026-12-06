//! The message search results shown in the main region.

use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, scroll::ScrollableElement as _,
        skeleton::Skeleton,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::model::{Channel, Message, SearchSnapshot, ThreadId};

use crate::app::{ChatTarget, Ui, View};
use crate::format::{self, PillColors};
use crate::views;

/// How many results the list shows at most.
const RESULT_LIMIT: u32 = 200;

/// Cache and delivery key for a search request: `(node, revision, trimmed_query)`.
type SearchKey = (Option<String>, u64, String);

/// Lifecycle state of [`Search`].
#[derive(Debug, PartialEq, Eq)]
enum SearchState {
    /// Freshly constructed before its first [`Search::sync`].
    Idle,
    /// A background search is in flight for `key` under generation `seq`.
    Loading { seq: u64, key: SearchKey },
    /// Results (or an empty state) have been settled for `key`.
    Loaded { key: SearchKey },
}

impl SearchState {
    /// Returns the key this state corresponds to, if not [`SearchState::Idle`].
    fn key(&self) -> Option<&SearchKey> {
        match self {
            SearchState::Idle => None,
            SearchState::Loading { key, .. } | SearchState::Loaded { key } => Some(key),
        }
    }
}

/// One cached search hit whose thread title and [`ChatTarget`] were captured
/// atomically from the same SQLite WAL snapshot as `message`.
struct CachedHit {
    /// The matched message.
    message: Message,
    /// Display title of the conversation in that snapshot.
    title: String,
    /// Exact `(node, thread, channel_secret)` identity captured in that snapshot.
    target: ChatTarget,
}

/// Fingerprint of a node's channel slot identities (`idx` and 16-byte secret).
fn channels_signature(channels: &[Channel]) -> Vec<(u8, [u8; 16])> {
    channels.iter().map(|c| (c.idx, c.secret)).collect()
}

/// Extracts `(node, revision, trimmed_query)` when [`Ui::view`] is
/// [`View::Search`], or `None` otherwise.
fn current_search_key(ui: &Ui) -> Option<SearchKey> {
    match &ui.view {
        View::Search(query) => Some((ui.node.clone(), ui.revision, query.trim().to_string())),
        _ => None,
    }
}

/// The header's detail line: how many messages match `query`, and that only the
/// newest are listed when there are more than [`RESULT_LIMIT`].
fn result_count(count: usize, query: &str) -> String {
    match count {
        1 => format!("1 message matches “{query}”"),
        n if n >= RESULT_LIMIT as usize => format!("Newest {n} messages matching “{query}”"),
        n => format!("{n} messages match “{query}”"),
    }
}

/// Stateful search results view mounted while [`View::Search`] is active.
/// Executes [`hedgerow_core::store::Store::search_snapshot`] on the tokio
/// blocking pool and renders cached hits without touching SQLite on render.
pub struct Search {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Scroll handle for the results list.
    scroll: ScrollHandle,
    /// Current loading / loaded state keyed by `(node, revision, trimmed_query)`.
    state: SearchState,
    /// Monotonic generation counter incremented whenever a search is started
    /// or cancelled.
    seq: u64,
    /// Cached hits from the last completed snapshot, retained across same-node
    /// same-channel query/revision updates to avoid flicker.
    hits: Vec<CachedHit>,
    /// Channel slot fingerprint of the retained `hits` batch.
    channels_sig: Vec<(u8, [u8; 16])>,
    /// Node id of the retained `hits` batch.
    loaded_node: Option<String>,
    /// Trimmed query string of the retained `hits` batch.
    loaded_query: String,
    /// Whether `hits` holds a settled batch for the current `(node, channels_sig)`.
    has_loaded_once: bool,
    /// Active foreground task awaiting the blocking search worker.
    search_task: Option<Task<()>>,
    /// Subscription observing [`Ui`] for search, node, revision, and clock updates.
    _subscription: Subscription,
}

impl Search {
    /// Creates the search view entity, subscribes to [`Ui`], and immediately
    /// reconciles the initial [`View::Search`] query.
    pub fn new(ui: Entity<Ui>, cx: &mut Context<Self>) -> Search {
        let subscription = cx.observe(&ui, |this, _, cx| {
            this.sync(cx);
            cx.notify();
        });
        let mut search = Search {
            ui,
            scroll: ScrollHandle::new(),
            state: SearchState::Idle,
            seq: 0,
            hits: Vec::new(),
            channels_sig: Vec::new(),
            loaded_node: None,
            loaded_query: String::new(),
            has_loaded_once: false,
            search_task: None,
            _subscription: subscription,
        };

        search.sync(cx);

        search
    }

    /// Number of cached hits currently held by this view.
    #[cfg(test)]
    pub(crate) fn hits_len(&self) -> usize {
        self.hits.len()
    }

    /// Reconciles the active or completed search with the current [`Ui`] state.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(new_key) = current_search_key(self.ui.read(cx)) else {
            self.seq += 1;
            self.search_task = None;

            return;
        };

        if self.state.key() == Some(&new_key) {
            return;
        }

        let new_channels_sig = channels_signature(&self.ui.read(cx).cached_channels());
        let node_or_channels_changed =
            self.loaded_node != new_key.0 || self.channels_sig != new_channels_sig;

        if node_or_channels_changed {
            self.hits.clear();
            self.has_loaded_once = false;
            self.loaded_node = new_key.0.clone();
            self.channels_sig = new_channels_sig;
        }

        let (Some(node), false) = (new_key.0.clone(), new_key.2.is_empty()) else {
            self.seq += 1;
            self.search_task = None;
            self.hits.clear();
            self.loaded_node = new_key.0.clone();
            self.loaded_query = new_key.2.clone();
            self.has_loaded_once = true;
            self.state = SearchState::Loaded { key: new_key };

            return;
        };

        let (store, runtime) = {
            let ui = self.ui.read(cx);

            (ui.store.clone(), ui.runtime.clone())
        };
        #[cfg(test)]
        let gate = self.ui.read(cx).take_search_gate();

        self.seq += 1;
        let seq = self.seq;
        let expected_key = new_key.clone();
        let query = new_key.2.clone();

        self.state = SearchState::Loading { seq, key: new_key };

        self.search_task = Some(cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn_blocking(move || {
                    let result = store.search_snapshot(&node, &query, RESULT_LIMIT);

                    #[cfg(test)]
                    if let Some(gate) = gate {
                        let _ = gate.captured_tx.send(());
                        let _ = gate.release_rx.recv();
                    }

                    result
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.finish_search(seq, &expected_key, result, cx);
            });
        }));
    }

    /// Delivers a completed background search result if its generation `seq`,
    /// view kind, and `(node, revision, trimmed_query)` key are still current.
    fn finish_search(
        &mut self,
        seq: u64,
        expected_key: &SearchKey,
        result: Result<hedgerow_core::Result<SearchSnapshot>, tokio::task::JoinError>,
        cx: &mut Context<Self>,
    ) {
        let is_current = {
            let ui = self.ui.read(cx);

            self.seq == seq
                && matches!(ui.view, View::Search(_))
                && current_search_key(ui).as_ref() == Some(expected_key)
        };

        if !is_current {
            return;
        }

        let (node, _, query) = expected_key;

        match result {
            Ok(Ok(snapshot)) => {
                self.hits = snapshot
                    .hits
                    .into_iter()
                    .map(|hit| CachedHit {
                        title: hit.title,
                        target: ChatTarget {
                            thread: hit.message.thread.clone(),
                            node: node.clone(),
                            secret: hit.channel_secret,
                        },
                        message: hit.message,
                    })
                    .collect();
                self.channels_sig = channels_signature(&snapshot.channels);
                self.loaded_node = node.clone();
                self.loaded_query = query.clone();
            }
            Ok(Err(e)) => {
                tracing::warn!("search messages: {e}");
                self.hits.clear();
                self.loaded_node = node.clone();
                self.loaded_query = query.clone();
            }
            Err(join_err) => {
                if join_err.is_cancelled() {
                    return;
                }

                tracing::warn!("search messages task failed: {join_err}");
                self.hits.clear();
                self.loaded_node = node.clone();
                self.loaded_query = query.clone();
            }
        }

        self.has_loaded_once = true;
        self.state = SearchState::Loaded {
            key: expected_key.clone(),
        };
        self.search_task = None;
        cx.notify();
    }
}

impl Render for Search {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = self.ui.read(cx).now;
        let searching = matches!(self.state, SearchState::Loading { .. });
        let initial_loading = searching && !self.has_loaded_once;
        let detail = if initial_loading {
            "Searching…".to_string()
        } else {
            result_count(self.hits.len(), &self.loaded_query)
        };
        let empty = !searching && self.hits.is_empty();
        let theme = cx.theme();
        let bg = theme.background;
        let empty_bg = theme.secondary;
        let colors = HitColors {
            bg,
            border: theme.border,
            muted: theme.muted_foreground,
            hover_bg: theme.list_hover,
            mark: format::pill_colors(theme.primary, bg),
        };
        let hit_rows: Vec<AnyElement> = self
            .hits
            .iter()
            .map(|hit| {
                render_hit(self.ui.clone(), hit, &self.loaded_query, now, colors, cx)
                    .into_any_element()
            })
            .collect();

        div()
            .id("search-results")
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
                    .border_color(colors.border)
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
                                    .child(views::text("Search")),
                            )
                            .child(
                                div()
                                    .text_size(views::TEXT_CAPTION)
                                    .text_color(colors.muted)
                                    .truncate()
                                    .child(views::text(detail)),
                            ),
                    ),
            )
            .child(
                div()
                    .id("search-scroll")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(views::GUTTER)
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .when(initial_loading, |d| d.child(render_skeleton(colors.border)))
                    .when(empty, |d| {
                        d.child(
                            div()
                                .id("search-empty")
                                .test_support()
                                .m_auto()
                                .p(px(24.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(10.))
                                .text_color(colors.muted)
                                .child(
                                    div()
                                        .size(px(44.))
                                        .rounded_full()
                                        .bg(empty_bg)
                                        .border_1()
                                        .border_color(colors.border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(IconName::Search)
                                                .with_size(px(20.))
                                                .text_color(colors.muted),
                                        ),
                                )
                                .child(views::text("No messages match")),
                        )
                    })
                    .children(hit_rows)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

/// Renders four calm placeholder cards while the initial background search
/// snapshot is in flight.
fn render_skeleton(border: Hsla) -> impl IntoElement {
    div()
        .id("search-skeleton")
        .test_support()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(8.))
        .children((0..4usize).map(|ix| {
            div()
                .id(("search-skeleton-card", ix))
                .flex_none()
                .p(px(10.))
                .rounded(views::RADIUS_CONTROL)
                .border_1()
                .border_color(border)
                .flex()
                .items_start()
                .gap(px(10.))
                .child(Skeleton::new().flex_none().size(px(26.)).rounded_full())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(Skeleton::new().w(px(110.)).h(px(12.)).rounded(px(4.)))
                                .child(
                                    Skeleton::new()
                                        .secondary()
                                        .w(px(56.))
                                        .h(px(10.))
                                        .rounded(px(4.)),
                                ),
                        )
                        .child(
                            Skeleton::new()
                                .secondary()
                                .w_full()
                                .h(px(12.))
                                .rounded(px(4.)),
                        ),
                )
        }))
}

/// Pre-resolved theme colours for a search result row.
#[derive(Clone, Copy)]
struct HitColors {
    /// Pane surface background.
    bg: Hsla,
    /// Bottom hairline colour.
    border: Hsla,
    /// Muted foreground for sender and time.
    muted: Hsla,
    /// Hover background colour.
    hover_bg: Hsla,
    /// Highlight chip colours for matched substrings.
    mark: PillColors,
}

/// One result row: leading channel badge or DM monogram, thread title, sender,
/// time, and text with matches marked. Clicking it opens the thread at that
/// message, unless the node or channel it was drawn for (`hit.target`) has
/// changed.
fn render_hit(
    ui: Entity<Ui>,
    hit: &CachedHit,
    query: &str,
    now: i64,
    colors: HitColors,
    cx: &App,
) -> impl IntoElement {
    let time = format::relative_time(now, format::display_ts(&hit.message));
    let id = hit.message.id;
    let row_key = u64::try_from(id).unwrap_or(0);
    let target = hit.target.clone();
    let leading: AnyElement = match &hit.message.thread {
        ThreadId::Channel(idx) => {
            let icon_name = if *idx == 0 {
                AssetIconName::Radio
            } else if hit.title.starts_with('#') {
                AssetIconName::Hash
            } else {
                AssetIconName::Lock
            };
            let accent = views::categorical_color(&hit.title, cx.theme());
            let pill = format::pill_colors(accent, colors.bg);

            div()
                .flex_none()
                .size(px(24.))
                .rounded(px(6.))
                .bg(pill.bg)
                .border_1()
                .border_color(pill.border)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    views::extra_icon(icon_name)
                        .with_size(px(13.))
                        .text_color(pill.fg),
                )
                .into_any_element()
        }
        ThreadId::Contact(_) => {
            views::monogram_avatar(&hit.title, 26., colors.bg, cx).into_any_element()
        }
    };

    div()
        .id(("search-hit-row", row_key))
        .test_support()
        .flex_none()
        .child(
            div()
                .id("search-hit")
                .test_support()
                .w_full()
                .p(px(8.))
                .border_b_1()
                .border_color(colors.border)
                .cursor_pointer()
                .hover(move |s| s.bg(colors.hover_bg))
                .on_click(move |_, _, cx| {
                    ui.update(cx, |ui, cx| ui.open_message(&target, id, cx));
                })
                .flex()
                .items_start()
                .gap(px(10.))
                .child(div().flex_none().pt(px(2.)).child(leading))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(views::text(hit.title.clone())),
                                )
                                .when_some(hit.message.sender.as_deref(), |d, sender| {
                                    d.child(
                                        div()
                                            .id("result-sender")
                                            .min_w_0()
                                            .text_size(views::TEXT_CAPTION)
                                            .text_color(colors.muted)
                                            .child(marked(sender, query, colors.mark)),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .ml_auto()
                                        .text_size(views::TEXT_CAPTION)
                                        .text_color(colors.muted)
                                        .child(views::text(time)),
                                ),
                        )
                        .child(div().id("result-text").child(marked(
                            &hit.message.text,
                            query,
                            colors.mark,
                        ))),
                ),
        )
}

/// Renders `text` with every match of `query` in a marked `("mark", n)`
/// highlight chip drawn through [`views::text`].
fn marked(text: &str, query: &str, mark: PillColors) -> impl IntoElement {
    let pieces = format::highlight(text, query);
    let mut mark_index = 0usize;

    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .children(pieces.into_iter().map(|(piece, hit)| {
            if hit {
                let n = mark_index;

                mark_index += 1;

                div()
                    .id(("mark", n))
                    .test_support()
                    .px(px(3.))
                    .rounded(px(4.))
                    .bg(mark.bg)
                    .border_1()
                    .border_color(mark.border)
                    .text_color(mark.fg)
                    .font_weight(FontWeight::MEDIUM)
                    .child(views::text(piece.to_string()))
                    .into_any_element()
            } else {
                views::text(piece.to_string()).into_any_element()
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    mod result_count {
        use super::*;

        #[test]
        fn should_say_newest_when_the_list_is_capped() {
            assert_eq!(result_count(1, "hi"), "1 message matches “hi”");
            assert_eq!(result_count(3, "hi"), "3 messages match “hi”");
            assert_eq!(result_count(200, "hi"), "Newest 200 messages matching “hi”");
        }
    }
}
