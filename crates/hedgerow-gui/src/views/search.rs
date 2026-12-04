//! The message search results shown in the main region.

use gpui_kit::{
    App, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{ActiveTheme as _, scroll::ScrollableElement as _},
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::model::{Message, ThreadId, ThreadSummary};

use crate::app::{ChatTarget, Ui};
use crate::format;
use crate::views;

/// How many results the list shows at most.
const RESULT_LIMIT: u32 = 200;

/// The title to show for `thread`: its row in `summaries`, else a name made
/// from the thread itself (a slot with no stored channel has no row).
fn thread_title(summaries: &[ThreadSummary], thread: &ThreadId) -> String {
    summaries.iter().find(|s| s.thread == *thread).map_or_else(
        || match thread {
            ThreadId::Channel(idx) => format!("Channel {idx}"),
            ThreadId::Contact(prefix) => prefix.clone(),
        },
        |s| s.title.clone(),
    )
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

/// Renders the newest messages of the connected node that contain `query`,
/// newest first. `query` is the text as typed.
pub fn render(
    ui_entity: &Entity<Ui>,
    query: &str,
    scroll: &ScrollHandle,
    cx: &App,
) -> impl IntoElement {
    let query = query.trim().to_string();
    let (node, now, hits, summaries, channels) = {
        let ui = ui_entity.read(cx);
        let node = ui.node.clone();
        let (hits, summaries, channels) = match &node {
            Some(node) => (
                ui.store
                    .search(node, &query, RESULT_LIMIT)
                    .unwrap_or_else(|e| {
                        tracing::warn!("search messages: {e}");
                        Vec::new()
                    }),
                ui.store.threads(node).unwrap_or_default(),
                ui.store.channels(node).unwrap_or_default(),
            ),
            None => (Vec::new(), Vec::new(), Vec::new()),
        };

        (node, ui.now, hits, summaries, channels)
    };
    let detail = result_count(hits.len(), &query);
    let theme = cx.theme();
    let colors = HitColors {
        border: theme.border,
        muted: theme.muted_foreground,
        hover_bg: theme.list_hover,
        mark_bg: theme.primary.opacity(0.35),
    };
    let empty = hits.is_empty();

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
                .track_scroll(scroll)
                .vertical_scrollbar(scroll)
                .px(views::GUTTER)
                .py(px(8.))
                .flex()
                .flex_col()
                .when(empty, |d| {
                    d.child(
                        div()
                            .id("search-empty")
                            .test_support()
                            .m_auto()
                            .p(px(24.))
                            .text_color(colors.muted)
                            .child(views::text("No messages match")),
                    )
                })
                .children(hits.into_iter().map(|message| {
                    let title = thread_title(&summaries, &message.thread);
                    let target =
                        ChatTarget::in_channels(&channels, node.clone(), message.thread.clone());

                    render_hit(
                        ui_entity.clone(),
                        message,
                        title,
                        target,
                        &query,
                        now,
                        colors,
                    )
                })),
        )
}

/// Pre-resolved theme colours for a search result row.
#[derive(Clone, Copy)]
struct HitColors {
    /// Bottom hairline colour.
    border: Hsla,
    /// Muted foreground for sender and time.
    muted: Hsla,
    /// Hover background colour.
    hover_bg: Hsla,
    /// Highlight fill for matched substrings.
    mark_bg: Hsla,
}

/// One result row: thread title, sender, time, and text with matches marked.
/// Clicking it opens the thread at that message, unless the node or channel it
/// was drawn for (`target`) has changed.
fn render_hit(
    ui: Entity<Ui>,
    message: Message,
    title: String,
    target: ChatTarget,
    query: &str,
    now: i64,
    colors: HitColors,
) -> impl IntoElement {
    let time = format::relative_time(now, format::display_ts(&message));
    let id = message.id;
    let row_key = u64::try_from(id).unwrap_or(0);

    div().id(("search-hit-row", row_key)).test_support().child(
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
                            .child(views::text(title)),
                    )
                    .when_some(message.sender.as_deref(), |d, sender| {
                        d.child(
                            div()
                                .id("result-sender")
                                .min_w_0()
                                .text_size(views::TEXT_CAPTION)
                                .text_color(colors.muted)
                                .child(marked(sender, query, colors.mark_bg)),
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
            .child(
                div()
                    .id("result-text")
                    .child(marked(&message.text, query, colors.mark_bg)),
            ),
    )
}

/// Renders `text` with every match of `query` in a marked `("mark", n)`
/// segment drawn through [`views::text`].
fn marked(text: &str, query: &str, mark_bg: Hsla) -> impl IntoElement {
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
                    .bg(mark_bg)
                    .rounded(px(2.))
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
    use hedgerow_core::model::NotifyMode;

    fn summary(thread: ThreadId, title: &str) -> ThreadSummary {
        ThreadSummary {
            thread,
            title: title.into(),
            last_sender: None,
            last_text: None,
            last_at: None,
            unread: 0,
            notify: NotifyMode::Default,
            archived: false,
        }
    }

    mod thread_title {
        use super::*;

        #[test]
        fn should_use_the_summary_title_when_the_thread_is_listed() {
            let listed = [summary(ThreadId::Channel(1), "#test")];

            assert_eq!(thread_title(&listed, &ThreadId::Channel(1)), "#test");
        }

        #[test]
        fn should_name_an_unlisted_slot_and_an_unlisted_contact() {
            assert_eq!(thread_title(&[], &ThreadId::Channel(4)), "Channel 4");
            assert_eq!(
                thread_title(&[], &ThreadId::Contact("a1a1a1".into())),
                "a1a1a1"
            );
        }
    }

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
