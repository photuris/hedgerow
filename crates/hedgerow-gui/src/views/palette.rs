//! Modal command palette (`Ctrl+K` / `Cmd+K`): quick switcher across visible
//! conversations, contacts, and built-in or connected radio actions.

use std::collections::HashSet;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render, Role, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Sizable as _,
        input::{Input, InputState},
        scroll::ScrollableElement as _,
    },
    deferred, div,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::model::{Channel, Contact, ThreadId, ThreadSummary};
use hedgerow_core::session::{Command, ConnState, Guard};

use crate::app::{ChatTarget, Close, SettingsTab, Ui, View, connected_node, visible_threads};
use crate::format;
use crate::views::{
    self,
    input::{Ownership, ValueSync},
    layers::{LayerStack, PRIORITY_PALETTE},
};

/// Leading visual icon variant for a command palette row.
#[derive(Clone, Debug)]
enum PaletteLeading {
    /// Channel icon (`#` for hashtag/public channels, lock for private).
    Channel { private: bool },
    /// Monogram avatar for a direct conversation or contact.
    Monogram(String),
    /// Bundled icon for a built-in or radio action.
    Icon(AssetIconName),
}

/// Action executed when a command palette row is activated.
#[derive(Clone, Debug)]
enum PaletteAction {
    /// Open a conversation, validated against the `ChatTarget` captured at build time.
    Conversation(ChatTarget),
    /// Open a direct thread with a contact, validated against the node captured at build time.
    Contact {
        node: Option<String>,
        prefix: String,
    },
    /// Mark all conversations read.
    MarkAllRead,
    /// Open the contacts view.
    OpenContacts,
    /// Open a specific settings tab.
    OpenSettings(SettingsTab),
    /// Collapse or expand the sidebar.
    ToggleSidebar,
    /// Send a connected radio command guarded by the node captured at build time.
    Radio { node: String, cmd: Command },
}

/// One selectable entry in the command palette list.
#[derive(Clone, Debug)]
struct PaletteItem {
    /// Primary display label.
    label: String,
    /// Optional secondary caption (e.g. unread badge text or key prefix).
    detail: Option<String>,
    /// Optional keyboard shortcut chip rendered on the trailing edge.
    shortcut: Option<String>,
    /// Leading visual glyph or monogram.
    leading: PaletteLeading,
    /// Action triggered on click or Enter.
    action: PaletteAction,
}

/// Maps a zero-based logical item index into the flat child index of the
/// palette scroll container, accounting for one section eyebrow child before
/// each non-empty section. Returns `None` when `logical_ix` is out of bounds.
pub(crate) fn palette_child_index(section_counts: &[usize], logical_ix: usize) -> Option<usize> {
    let mut remaining = logical_ix;
    let mut child_ix = 0;

    for &count in section_counts {
        if count == 0 {
            continue;
        }

        child_ix += 1;

        if remaining < count {
            return Some(child_ix + remaining);
        }

        child_ix += count;
        remaining -= count;
    }

    None
}

/// Clamps `selected` into `0..len`, returning `0` when the list is empty.
pub(crate) fn clamp_selection(selected: usize, len: usize) -> usize {
    selected.min(len.saturating_sub(1))
}

/// Builds the filtered list of palette items and per-section counts
/// `[conversations, contacts, actions]` for `query`.
fn build_items(
    query: &str,
    node: Option<&String>,
    state: &ConnState,
    threads: &[ThreadSummary],
    channels: &[Channel],
    contacts: &[Contact],
    unread_total: u32,
) -> (Vec<PaletteItem>, [usize; 3]) {
    let needle = query.trim().to_lowercase();
    let matches_text = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);

    let mut items = Vec::new();
    let mut matched_dm_prefixes: HashSet<String> = HashSet::new();

    // Section 1: Conversations (non-archived visible threads in sidebar order).
    let mut conv_count = 0usize;

    for summary in visible_threads(threads) {
        if !matches_text(&summary.title) {
            continue;
        }

        if let ThreadId::Contact(prefix) = &summary.thread {
            matched_dm_prefixes.insert(prefix.clone());
        }

        let target = ChatTarget::in_channels(channels, node.cloned(), summary.thread.clone());
        let leading = match &summary.thread {
            ThreadId::Channel(idx) => {
                let private = *idx != 0 && !summary.title.starts_with('#');

                PaletteLeading::Channel { private }
            }
            ThreadId::Contact(_) => PaletteLeading::Monogram(summary.title.clone()),
        };
        let detail = (summary.unread > 0).then(|| format!("{} unread", summary.unread));

        items.push(PaletteItem {
            label: summary.title.clone(),
            detail,
            shortcut: None,
            leading,
            action: PaletteAction::Conversation(target),
        });
        conv_count += 1;
    }

    // Section 2: Contacts not already shown in the matched Conversations section.
    let mut contact_count = 0usize;

    for contact in contacts {
        let prefix = contact.prefix();

        if matched_dm_prefixes.contains(&prefix) {
            continue;
        }

        let name_matches = matches_text(&contact.name);
        let key_matches =
            !needle.is_empty() && contact.public_key.to_lowercase().starts_with(&needle);

        if !name_matches && !key_matches {
            continue;
        }

        items.push(PaletteItem {
            label: contact.name.clone(),
            detail: Some(prefix.clone()),
            shortcut: None,
            leading: PaletteLeading::Monogram(contact.name.clone()),
            action: PaletteAction::Contact {
                node: node.cloned(),
                prefix,
            },
        });
        contact_count += 1;
    }

    // Section 3: Actions (built-in + connected-only radio actions).
    let mut action_count = 0usize;
    let mut push_action =
        |label: &str, shortcut: Option<String>, icon: AssetIconName, action: PaletteAction| {
            if matches_text(label) {
                items.push(PaletteItem {
                    label: label.to_string(),
                    detail: None,
                    shortcut,
                    leading: PaletteLeading::Icon(icon),
                    action,
                });
                action_count += 1;
            }
        };

    if unread_total > 0 {
        push_action(
            "Mark all read",
            None,
            AssetIconName::CheckCheck,
            PaletteAction::MarkAllRead,
        );
    }

    push_action(
        "Open Contacts",
        None,
        AssetIconName::Users,
        PaletteAction::OpenContacts,
    );
    push_action(
        "Settings: Connection",
        Some(format::chord(",")),
        AssetIconName::Plug,
        PaletteAction::OpenSettings(SettingsTab::Connection),
    );
    push_action(
        "Settings: Device",
        None,
        AssetIconName::Cpu,
        PaletteAction::OpenSettings(SettingsTab::Device),
    );
    push_action(
        "Settings: Channels",
        None,
        AssetIconName::Hash,
        PaletteAction::OpenSettings(SettingsTab::Channels),
    );
    push_action(
        "Toggle sidebar",
        Some(format::chord("B")),
        AssetIconName::SlidersHorizontal,
        PaletteAction::ToggleSidebar,
    );

    if let Some(connected) = connected_node(state) {
        push_action(
            "Send advert",
            None,
            AssetIconName::Radio,
            PaletteAction::Radio {
                node: connected.clone(),
                cmd: Command::SendAdvert { flood: false },
            },
        );
        push_action(
            "Send flood advert",
            None,
            AssetIconName::RadioTower,
            PaletteAction::Radio {
                node: connected.clone(),
                cmd: Command::SendAdvert { flood: true },
            },
        );
        push_action(
            "Sync clock",
            None,
            AssetIconName::Clock,
            PaletteAction::Radio {
                node: connected.clone(),
                cmd: Command::SyncClock,
            },
        );
        push_action(
            "Refresh radio",
            None,
            AssetIconName::RefreshCw,
            PaletteAction::Radio {
                node: connected,
                cmd: Command::Refresh,
            },
        );
    }

    (items, [conv_count, contact_count, action_count])
}

/// Modal command palette view mounted by [`crate::app::Shell`] while
/// [`Ui::palette_open`] is `true`.
pub struct Palette {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Shell root focus handle restored when the palette closes.
    shell_focus: FocusHandle,
    /// Focus handle for the modal palette card.
    dialog_focus: FocusHandle,
    /// Opening generation captured from [`Ui::palette_gen`] when mounted.
    opening_gen: u64,
    /// Single-line filter input state.
    query_input: Entity<InputState>,
    /// Sync handle keeping `query_input` forwarding consistent.
    _query_sync: ValueSync,
    /// Current filter text.
    query: String,
    /// Flattened matching items in section order.
    items: Vec<PaletteItem>,
    /// Matching item counts for `[Conversations, Contacts, Actions]`.
    section_counts: [usize; 3],
    /// Zero-based logical index of the highlighted row.
    selected: usize,
    /// Scroll handle for the flat results container.
    scroll: ScrollHandle,
    /// Subscriptions kept alive with the palette.
    _subscriptions: Vec<Subscription>,
}

impl Palette {
    /// Creates the command palette for `opening_gen`, registers its modal layer,
    /// and schedules deferred focus onto its filter input.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        opening_gen: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Palette {
        let dialog_focus = cx.focus_handle();
        let query_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Jump to conversation, contact, or action…")
        });
        let observe_ui = cx.observe_in(&ui, window, |this, _, _, cx| {
            this.rebuild_items(false, cx);
            cx.notify();
        });
        let (query_sync, value_subs) = views::input::observe_value(
            &query_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                if value != this.query {
                    this.query = value;
                    this.rebuild_items(true, cx);
                    cx.notify();
                }
            },
        );
        let mut subscriptions = vec![observe_ui];

        subscriptions.extend(value_subs);

        layers.push(PRIORITY_PALETTE, dialog_focus.clone());
        window.focus(&dialog_focus, cx);

        let ui_focus = ui.clone();
        let layers_focus = layers.clone();
        let dialog_focus_check = dialog_focus.clone();
        let input_focus = query_input.downgrade();

        window.on_next_frame(move |window, cx| {
            let still_open = {
                let ui = ui_focus.read(cx);

                ui.palette_open && ui.palette_gen == opening_gen
            };

            if still_open
                && layers_focus.top().as_ref() == Some(&dialog_focus_check)
                && let Some(input) = input_focus.upgrade()
            {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        });

        let mut palette = Palette {
            ui,
            layers,
            shell_focus,
            dialog_focus,
            opening_gen,
            query_input,
            _query_sync: query_sync,
            query: String::new(),
            items: Vec::new(),
            section_counts: [0, 0, 0],
            selected: 0,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };

        palette.rebuild_items(true, cx);

        palette
    }

    /// Opening generation this palette instance was mounted for.
    pub fn opening_gen(&self) -> u64 {
        self.opening_gen
    }

    /// Removes this palette's focus handle from the shared [`LayerStack`].
    pub fn clear_layers(&self) {
        self.layers.remove(&self.dialog_focus);
    }

    /// Returns the filter input's [`FocusHandle`] for headless focus-race tests.
    #[cfg(test)]
    pub(crate) fn input_focus_handle(&self, cx: &App) -> FocusHandle {
        use gpui_kit::Focusable as _;

        self.query_input.read(cx).focus_handle(cx)
    }

    /// Returns the current logical selection index and item count for tests.
    #[cfg(test)]
    pub(crate) fn selection_state(&self) -> (usize, usize) {
        (self.selected, self.items.len())
    }

    /// Recomputes matching items from [`Ui`]. Resets `selected` to `0` on
    /// filter edits and clamps `selected` on live store/connection updates.
    fn rebuild_items(&mut self, reset_selection: bool, cx: &App) {
        let (node, state, threads, channels, contacts, unread_total) = {
            let ui = self.ui.read(cx);

            (
                ui.node.clone(),
                ui.state.clone(),
                ui.cached_threads(),
                ui.cached_channels(),
                ui.cached_contacts(),
                ui.cached_unread_total(),
            )
        };
        let (items, section_counts) = build_items(
            &self.query,
            node.as_ref(),
            &state,
            &threads,
            &channels,
            &contacts,
            unread_total,
        );

        self.items = items;
        self.section_counts = section_counts;

        if reset_selection {
            self.selected = 0;

            if palette_child_index(&self.section_counts, 0).is_some() {
                self.scroll.scroll_to_item(0);
            }
        } else {
            self.selected = clamp_selection(self.selected, self.items.len());
        }
    }

    /// Moves `selected` forward or backward with wrap-around and scrolls the
    /// active row into view using [`palette_child_index`].
    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.items.len();

        if len == 0 {
            return;
        }

        self.selected = if delta >= 0 {
            (self.selected + delta.unsigned_abs()) % len
        } else {
            let back = delta.unsigned_abs() % len;

            (self.selected + len - back) % len
        };

        if let Some(child_ix) = palette_child_index(&self.section_counts, self.selected) {
            self.scroll.scroll_to_item(child_ix);
        }

        cx.notify();
    }

    /// Closes the palette, removes its layer, and restores focus via the layer
    /// stack's focus net.
    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.layers.remove(&self.dialog_focus);
        self.ui.update(cx, |ui, cx| ui.close_palette(cx));
        self.layers.apply_net(&self.shell_focus, window, cx);
    }

    /// Activates the currently highlighted row, or does nothing when the list
    /// is empty.
    fn activate_selected(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.selected) else {
            return;
        };

        self.activate_action(item.action.clone(), window, cx);
    }

    /// Validates opening generation and target identity at delivery before
    /// executing `action`.
    fn activate_action(&self, action: PaletteAction, window: &mut Window, cx: &mut Context<Self>) {
        let still_open = {
            let ui = self.ui.read(cx);

            ui.palette_open && ui.palette_gen == self.opening_gen
        };

        if !still_open {
            return;
        }

        self.layers.remove(&self.dialog_focus);
        self.ui.update(cx, |ui, cx| {
            ui.close_palette(cx);

            match action {
                PaletteAction::Conversation(target) => {
                    let live = ChatTarget::of(&ui.store, ui.node.clone(), target.thread.clone());
                    let session_ok = connected_node(&ui.session.state())
                        .is_none_or(|n| Some(&n) == target.node.as_ref());

                    if ui.node != target.node || !session_ok || live != target {
                        ui.show_cancelled(cx);
                    } else {
                        ui.select(target.thread, cx);
                    }
                }
                PaletteAction::Contact { node, prefix } => {
                    let session_ok = connected_node(&ui.session.state())
                        .is_none_or(|n| Some(&n) == node.as_ref());

                    if ui.node != node || !session_ok {
                        ui.show_cancelled(cx);
                    } else {
                        ui.select(ThreadId::Contact(prefix), cx);
                    }
                }
                PaletteAction::MarkAllRead => {
                    ui.mark_all_read(cx);
                }
                PaletteAction::OpenContacts => {
                    ui.view = View::Contacts;
                    cx.notify();
                }
                PaletteAction::OpenSettings(tab) => {
                    ui.open_settings(tab, cx);
                }
                PaletteAction::ToggleSidebar => {
                    ui.toggle_sidebar(cx);
                }
                PaletteAction::Radio { node, cmd } => {
                    if ui.connected_node().as_deref() != Some(node.as_str()) {
                        ui.show_cancelled(cx);
                    } else {
                        ui.send_guarded(&node, Guard::Node, cmd);
                    }
                }
            }
        });
        self.layers.apply_net(&self.shell_focus, window, cx);
    }

    /// Renders one palette row at `logical_ix`.
    fn render_row(
        &self,
        logical_ix: usize,
        item: &PaletteItem,
        keyboard: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let active = logical_ix == self.selected;
        let row_bg = if active {
            theme.list_active
        } else {
            theme.popover
        };
        let muted = crate::theme::ensure_contrast(theme.muted_foreground, row_bg, 4.5);
        let primary = theme.primary;
        let hover_bg = theme.list_hover;
        let label = item.label.clone();
        let action = item.action.clone();
        let leading = match &item.leading {
            PaletteLeading::Channel { private } => {
                let icon = if *private {
                    AssetIconName::Lock
                } else {
                    AssetIconName::Hash
                };

                div()
                    .flex_none()
                    .w(px(22.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(if active { primary } else { muted })
                    .child(views::extra_icon(icon).with_size(px(14.)))
                    .into_any_element()
            }
            PaletteLeading::Monogram(name) => {
                views::monogram_avatar(name, 22.0, row_bg, cx).into_any_element()
            }
            PaletteLeading::Icon(icon) => div()
                .flex_none()
                .w(px(22.))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(if active { primary } else { muted })
                .child(views::extra_icon(*icon).with_size(px(14.)))
                .into_any_element(),
        };

        div()
            .id(("palette-row", logical_ix))
            .test_support()
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_selected(active)
            .relative()
            .flex_none()
            .w_full()
            .h(views::ROW_H)
            .px(px(12.))
            .rounded(views::RADIUS_CONTROL)
            .flex()
            .items_center()
            .gap(px(8.))
            .cursor_pointer()
            .when(active, |d| d.bg(theme.list_active))
            .when(active && keyboard, |d| {
                d.child(
                    div()
                        .id("palette-cursor")
                        .test_support()
                        .absolute()
                        .left(px(5.))
                        .size(px(4.))
                        .rounded_full()
                        .bg(primary),
                )
            })
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.activate_action(action.clone(), window, cx);
            }))
            .child(leading)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .truncate()
                    .child(views::text(label)),
            )
            .when_some(item.detail.clone(), |d, detail| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(views::TEXT_CAPTION)
                        .text_color(muted)
                        .child(views::text(detail)),
                )
            })
            .when_some(item.shortcut.clone(), |d, chord| {
                d.child(views::kbd_badge(chord, cx))
            })
            .into_any_element()
    }
}

impl Drop for Palette {
    fn drop(&mut self) {
        self.layers.remove(&self.dialog_focus);
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.layers
            .push(PRIORITY_PALETTE, self.dialog_focus.clone());

        let theme = cx.theme();
        let scrim = theme.overlay;
        let bg = theme.popover;
        let border = theme.border;
        let muted = theme.muted_foreground;

        // Build flat list children so each non-empty section contributes one
        // eyebrow header child followed by its rows, matching `palette_child_index`.
        let sections: [(&'static str, &'static str, usize); 3] = [
            (
                "palette-section-conversations",
                "Conversations",
                self.section_counts[0],
            ),
            (
                "palette-section-contacts",
                "Contacts",
                self.section_counts[1],
            ),
            ("palette-section-actions", "Actions", self.section_counts[2]),
        ];
        let mut children: Vec<AnyElement> = Vec::new();
        let mut cursor = 0usize;
        let keyboard = window.last_input_was_keyboard();

        for (sec_id, sec_title, count) in sections {
            if count == 0 {
                continue;
            }

            let top_pad = if children.is_empty() { px(4.) } else { px(10.) };

            children.push(
                div()
                    .id(sec_id)
                    .test_support()
                    .flex_none()
                    .px(px(10.))
                    .pt(top_pad)
                    .pb(px(4.))
                    .child(views::eyebrow(sec_title, cx))
                    .into_any_element(),
            );

            for ix in cursor..cursor + count {
                children.push(self.render_row(ix, &self.items[ix], keyboard, cx));
            }

            cursor += count;
        }

        let empty = children.is_empty();
        let card = div()
            .id("palette")
            .test_support()
            .role(Role::Dialog)
            .aria_label("Command palette")
            .key_context("Modal")
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Close, window, cx| {
                this.close(window, cx);
            }))
            .capture_key_down(cx.listener(|this, evt: &KeyDownEvent, window, cx| {
                if !this.dialog_focus.contains_focused(window, cx)
                    || evt.keystroke.modifiers.modified()
                {
                    return;
                }

                match evt.keystroke.key.as_str() {
                    "down" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.move_selection(1, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.move_selection(-1, cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.activate_selected(window, cx);
                    }
                    _ => {}
                }
            }))
            .occlude()
            .w(px(520.))
            .max_w(relative(0.92))
            .max_h(relative(0.75))
            .flex()
            .flex_col()
            .overflow_hidden()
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
                    .flex_none()
                    .px(px(12.))
                    .h(views::BAR_H)
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        views::extra_icon(AssetIconName::Command)
                            .with_size(px(15.))
                            .text_color(muted),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.query_input)
                                .id("palette-input")
                                .aria_label("Jump to conversation, contact, or action")
                                .w_full(),
                        ),
                    ),
            )
            .child(
                div()
                    .id("palette-list")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(6.))
                    .flex()
                    .flex_col()
                    .when(empty, |d| {
                        d.child(
                            div()
                                .id("palette-empty")
                                .test_support()
                                .px(px(10.))
                                .py(px(20.))
                                .flex()
                                .justify_center()
                                .text_size(views::TEXT_CAPTION)
                                .text_color(muted)
                                .child(views::text("No matching results")),
                        )
                    })
                    .children(children)
                    // Attach the scrollbar overlay after list children so ScrollHandle
                    // child indices match palette_child_index without a leading offset.
                    .vertical_scrollbar(&self.scroll),
            )
            .child(
                div()
                    .id("palette-footer")
                    .test_support()
                    .flex_none()
                    .px(px(12.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(border)
                    .text_size(views::TEXT_CAPTION)
                    .text_color(muted)
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .children([("↑↓", "navigate"), ("↵", "select"), ("Esc", "close")].map(
                        |(key, action)| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(views::kbd_badge(key, cx))
                                .child(views::text(action))
                        },
                    )),
            );

        deferred(
            div()
                .id("layer-palette")
                .test_support()
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(88.))
                .bg(scrim)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(window, cx);
                    }),
                )
                .child(card),
        )
        .with_priority(PRIORITY_PALETTE)
    }
}

#[cfg(test)]
mod tests {
    mod palette_and_perf_shell {
        use crate::views::palette::{clamp_selection, palette_child_index};

        #[test]
        fn palette_child_index_counts_eyebrows_and_checks_bounds() {
            assert_eq!(palette_child_index(&[0, 0, 0], 0), None);
            assert_eq!(palette_child_index(&[0, 0, 0], 1), None);

            assert_eq!(palette_child_index(&[0, 1, 0], 0), Some(1));
            assert_eq!(palette_child_index(&[0, 1, 0], 1), None);

            assert_eq!(palette_child_index(&[1, 1, 0], 0), Some(1));
            assert_eq!(palette_child_index(&[1, 1, 0], 1), Some(3));
            assert_eq!(palette_child_index(&[1, 1, 0], 2), None);

            assert_eq!(palette_child_index(&[0, 2, 1], 0), Some(1));
            assert_eq!(palette_child_index(&[0, 2, 1], 1), Some(2));
            assert_eq!(palette_child_index(&[0, 2, 1], 2), Some(4));
            assert_eq!(palette_child_index(&[0, 2, 1], 3), None);
        }

        #[test]
        fn clamp_selection_handles_empty_and_shrinking_lists() {
            assert_eq!(clamp_selection(0, 0), 0);
            assert_eq!(clamp_selection(3, 0), 0);
            assert_eq!(clamp_selection(1, 2), 1);
            assert_eq!(clamp_selection(1, 1), 0);
            assert_eq!(clamp_selection(5, 2), 1);
        }
    }
}
