//! The sidebar: top bar with collapse toggle and search field, connection
//! chip, conversation lists, archived group, navigation footer, and row menu.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::config::Transport;
use hedgerow_core::model::{NotifyMode, ThreadId, ThreadSummary};
use hedgerow_core::session::{Command, ConnState};

use crate::app::{Close, SettingsTab, Ui, View};
use crate::format::{self, BatteryLevel};
use crate::views::{
    self,
    input::{Ownership, ValueSync},
    layers::{LayerStack, PRIORITY_ROW_MENU},
};

/// Battery icon tier mapped from a 0..=100 charge percentage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatteryIconTier {
    /// 75 % to 100 %.
    Full,
    /// 40 % to 74 %.
    Medium,
    /// 15 % to 39 %.
    Low,
    /// Below 15 %.
    Critical,
}

impl BatteryIconTier {
    /// Lucide battery icon for this charge tier.
    fn icon(self) -> AssetIconName {
        match self {
            BatteryIconTier::Full => AssetIconName::BatteryFull,
            BatteryIconTier::Medium => AssetIconName::BatteryMedium,
            BatteryIconTier::Low => AssetIconName::BatteryLow,
            BatteryIconTier::Critical => AssetIconName::BatteryWarning,
        }
    }
}

/// Classifies a battery charge percentage into its icon tier:
/// `>= 75` -> [`BatteryIconTier::Full`], `>= 40` -> [`BatteryIconTier::Medium`],
/// `>= 15` -> [`BatteryIconTier::Low`], `< 15` -> [`BatteryIconTier::Critical`].
pub(crate) fn battery_icon_tier(pct: u8) -> BatteryIconTier {
    if pct >= 75 {
        BatteryIconTier::Full
    } else if pct >= 40 {
        BatteryIconTier::Medium
    } else if pct >= 15 {
        BatteryIconTier::Low
    } else {
        BatteryIconTier::Critical
    }
}

/// Lucide transport icon for the configured radio connection transport.
fn transport_icon(transport: Transport) -> AssetIconName {
    match transport {
        Transport::Ble => AssetIconName::Bluetooth,
        Transport::Serial => AssetIconName::Usb,
        Transport::Tcp => AssetIconName::Wifi,
    }
}

/// Where, for which thread, with which notification mode, and whether that
/// thread is archived, the row menu is open.
type MenuAt = (ThreadId, f64, f64, NotifyMode, bool);

/// Left sidebar view entity: owns the search box [`InputState`], the open row
/// menu, and the archived-group toggle.
pub struct Sidebar {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Focus handle of the shell root, restored when the row menu closes.
    shell_focus: FocusHandle,
    /// Single-line search input state.
    search_input: Entity<InputState>,
    /// Sync handle preventing echoed programmatic updates in `search_input`.
    search_sync: ValueSync,
    /// Last search text forwarded to or synced from [`Ui::search`].
    last_search: String,
    /// Currently open row context menu, if any.
    menu: Option<MenuAt>,
    /// Focus handle for the open row menu, dropped when the menu closes.
    menu_focus: Option<FocusHandle>,
    /// Whether the archived direct-message group is expanded.
    show_archived: bool,
    /// Scroll handle for the conversation list.
    threads_scroll: ScrollHandle,
    /// Entity and input subscriptions kept alive with the sidebar.
    _subscriptions: Vec<Subscription>,
}

impl Sidebar {
    /// Creates the sidebar view entity, wires the search field through
    /// [`views::input::observe_value`], and observes [`Ui`].
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sidebar {
        let initial_search = ui.read(cx).search.clone();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search messages")
                .default_value(initial_search.clone())
        });
        let observe_ui = cx.observe_in(&ui, window, |this, ui, window, cx| {
            let search = ui.read(cx).search.clone();

            if search != this.last_search {
                this.last_search = search.clone();
                this.search_sync
                    .set_value(&this.search_input, search, window, cx);
            }

            cx.notify();
        });
        let (search_sync, value_subs) = views::input::observe_value(
            &search_input,
            window,
            cx,
            |this, cx| {
                let search = this.ui.read(cx).search.clone();

                if search != this.last_search {
                    this.last_search = search.clone();

                    Ownership::Replace(search)
                } else {
                    Ownership::Current
                }
            },
            |this, value, _, cx| {
                if value != this.ui.read(cx).search {
                    this.last_search = value.clone();
                    this.ui.update(cx, |ui, cx| ui.set_search(value, cx));
                }
            },
        );
        let mut subscriptions = vec![observe_ui];

        subscriptions.extend(value_subs);

        Sidebar {
            ui,
            layers,
            shell_focus,
            search_input,
            search_sync,
            last_search: initial_search,
            menu: None,
            menu_focus: None,
            show_archived: false,
            threads_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Opens the row context menu at `at` and moves focus to it.
    fn open_menu(&mut self, at: MenuAt, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.menu_focus.take() {
            self.layers.remove(&old);
        }

        let handle = cx.focus_handle();

        self.layers.push(PRIORITY_ROW_MENU, handle.clone());
        window.focus(&handle, cx);
        self.menu = Some(at);
        self.menu_focus = Some(handle);
        cx.notify();
    }

    /// Closes the row context menu, drops its focus handle, and applies the
    /// focus net.
    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;

        if let Some(old) = self.menu_focus.take() {
            self.layers.remove(&old);
        }

        self.layers.apply_net(&self.shell_focus, window, cx);
        cx.notify();
    }

    /// Renders the top row: collapse button, message search box, and palette trigger.
    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let hide_title = format!("Hide sidebar ({})", format::chord("B"));
        let search_tip = format!("Search messages ({})", format::chord("F"));
        let palette_tip = format!("Quick switcher ({})", format::chord("K"));
        let ui_toggle = self.ui.clone();
        let ui_clear = self.ui.clone();
        let ui_palette = self.ui.clone();
        let has_search = !self.last_search.is_empty();

        div()
            .id("side-head")
            .test_support()
            .flex_none()
            .h(views::BAR_H)
            .px(px(8.))
            .gap(px(4.))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(
                Button::new("hide-sidebar")
                    .ghost()
                    .small()
                    .icon(IconName::PanelLeftClose)
                    .accessibility_label(hide_title.clone())
                    .tooltip(hide_title)
                    .on_click(move |_, _, cx| {
                        ui_toggle.update(cx, |ui, cx| ui.toggle_sidebar(cx));
                    }),
            )
            .child(
                div()
                    .id("search-wrap")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .aria_description(search_tip.clone())
                    .tooltip(move |window, cx| {
                        let tip = search_tip.clone();

                        Tooltip::element(move |_, _| views::text(tip.clone())).build(window, cx)
                    })
                    .on_action(cx.listener(|this, _: &Close, _, cx| {
                        this.ui
                            .update(cx, |ui, cx| ui.set_search(String::new(), cx));
                    }))
                    .child(
                        Input::new(&self.search_input)
                            .id("search")
                            .aria_label("Search messages")
                            .small()
                            .w_full(),
                    ),
            )
            .when(has_search, |d| {
                d.child(
                    Button::new("search-clear")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label("Clear search")
                        .tooltip("Clear search (Esc)")
                        .on_click(move |_, _, cx| {
                            ui_clear.update(cx, |ui, cx| ui.set_search(String::new(), cx));
                        }),
                )
            })
            .child(
                Button::new("open-palette")
                    .ghost()
                    .xsmall()
                    .icon(views::extra_icon(AssetIconName::Command))
                    .accessibility_label(palette_tip.clone())
                    .tooltip(palette_tip)
                    .on_click(move |_, _, cx| {
                        ui_palette.update(cx, |ui, cx| ui.open_palette(cx));
                    }),
            )
    }

    /// Renders the inset raised connection card: tinted transport badge,
    /// device name, state, and color-coded battery indicator.
    fn render_conn_chip(&self, cx: &App) -> impl IntoElement {
        let ui = self.ui.read(cx);
        let state = ui.state.clone();
        let transport = ui.config.connection.transport;
        let theme = cx.theme();
        let card_bg = theme.secondary;
        let muted = theme.muted_foreground;
        let hover_bg = theme.list_hover;
        let (badge_bg, badge_border, badge_fg, connecting, label, battery) = match &state {
            ConnState::Connected(device) => {
                let pill = format::pill_colors(theme.success, card_bg);
                let battery = device.battery_mv.map(|mv| {
                    let pct = format::battery_percent(mv);
                    let tier = battery_icon_tier(pct);
                    let color = match format::battery_level(mv) {
                        BatteryLevel::Critical => theme.danger,
                        BatteryLevel::Low => theme.warning,
                        BatteryLevel::Normal => muted,
                    };

                    (tier.icon(), format!("{pct}%"), color)
                });

                (
                    pill.bg,
                    pill.border,
                    pill.fg,
                    false,
                    "Connected".to_string(),
                    battery,
                )
            }
            ConnState::Connecting => {
                let pill = format::pill_colors(theme.warning, card_bg);

                (
                    pill.bg,
                    pill.border,
                    pill.fg,
                    true,
                    "Connecting…".to_string(),
                    None,
                )
            }
            ConnState::Failed(reason) => {
                let pill = format::pill_colors(theme.danger, card_bg);

                (
                    pill.bg,
                    pill.border,
                    pill.fg,
                    false,
                    format!("Failed: {reason}"),
                    None,
                )
            }
            ConnState::Disconnected => (
                theme.muted,
                theme.border,
                muted,
                false,
                "Disconnected".to_string(),
                None,
            ),
        };
        let target_tab = match &state {
            ConnState::Connected(_) => SettingsTab::Device,
            ConnState::Connecting | ConnState::Disconnected | ConnState::Failed(_) => {
                SettingsTab::Connection
            }
        };
        let show_reconnect = matches!(state, ConnState::Disconnected | ConnState::Failed(_));
        let name = ui
            .cached_device()
            .map_or_else(|| "No radio".to_string(), |device| device.name);
        let tip = label.clone();
        let ui_chip = self.ui.clone();
        let session_reconnect = ui.session.clone();
        let warning = theme.warning;

        div()
            .id("conn-chip")
            .test_support()
            .flex_none()
            .mx(px(8.))
            .my(px(8.))
            .p(px(10.))
            .rounded(px(10.))
            .bg(card_bg)
            .border_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, _, cx| {
                ui_chip.update(cx, |ui, cx| ui.open_settings(target_tab, cx));
            })
            .aria_description(label.clone())
            .tooltip(move |window, cx| {
                let tip = tip.clone();

                Tooltip::element(move |_, _| views::text(tip.clone())).build(window, cx)
            })
            .child(
                div()
                    .flex_none()
                    .size(px(28.))
                    .rounded(px(8.))
                    .bg(badge_bg)
                    .border_1()
                    .border_color(badge_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if connecting {
                        Spinner::new().xsmall().color(warning).into_any_element()
                    } else {
                        views::extra_icon(transport_icon(transport))
                            .with_size(px(14.))
                            .text_color(badge_fg)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("conn-name")
                            .test_support()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(views::text(name)),
                    )
                    .child(
                        div()
                            .id("conn-state")
                            .test_support()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .min_w_0()
                            .text_size(views::TEXT_CAPTION)
                            .text_color(muted)
                            .child(div().min_w_0().truncate().child(views::text(label)))
                            .when_some(battery, |d, (icon_name, pct_text, color)| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.))
                                        .text_color(color)
                                        .child(views::text("·"))
                                        .child(
                                            views::extra_icon(icon_name)
                                                .with_size(px(13.))
                                                .text_color(color),
                                        )
                                        .child(views::text(pct_text)),
                                )
                            }),
                    ),
            )
            .when(show_reconnect, |d| {
                d.child(
                    div().flex_none().child(views::labelled(
                        Button::new("conn-reconnect")
                            .secondary()
                            .xsmall()
                            .label("Reconnect")
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                session_reconnect.send(Command::Connect);
                            }),
                        "Reconnect",
                    )),
                )
            })
    }

    /// Renders one conversation row in the sidebar.
    fn render_row(
        &self,
        summary: ThreadSummary,
        selected: bool,
        now: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let time = summary
            .last_at
            .map(|at| format::relative_time(now, at))
            .unwrap_or_default();
        let preview = row_preview(&summary);
        let key = format!("{}:{}", summary.thread.kind(), summary.thread.key());
        let select_thread = summary.thread.clone();
        let menu_thread = summary.thread.clone();
        let (notify, archived) = (summary.notify, summary.archived);
        let unread = summary.unread;
        let theme = cx.theme();
        let active_bg = theme.list_active;
        let hover_bg = theme.list_hover;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let badge_bg = theme.primary;
        let badge_fg = theme.primary_foreground;
        let row_surface = if selected { active_bg } else { theme.sidebar };
        let ui_select = self.ui.clone();
        let row_id = views::keyed_id("thread-row", key.clone());
        let muted_id = views::keyed_id("muted", key);
        let leading: AnyElement = match &summary.thread {
            ThreadId::Channel(idx) => {
                let icon_name = if *idx == 0 {
                    AssetIconName::Radio
                } else if summary.title.starts_with('#') {
                    AssetIconName::Hash
                } else {
                    AssetIconName::Lock
                };
                let accent = views::categorical_color(&summary.title, theme);
                let pill = format::pill_colors(accent, row_surface);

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
                views::monogram_avatar(&summary.title, 26., row_surface, cx).into_any_element()
            }
        };

        div()
            .id(row_id)
            .test_support()
            .aria_label(summary.title.clone())
            .aria_selected(selected)
            .relative()
            .flex_none()
            .w_full()
            .pl(px(10.))
            .pr(px(8.))
            .py(px(7.))
            .rounded(views::RADIUS_CONTROL)
            .cursor_pointer()
            .when(selected, |d| d.bg(active_bg))
            .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(move |_, _, cx| {
                ui_select.update(cx, |ui, cx| ui.select(select_thread.clone(), cx));
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, evt: &gpui_kit::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(
                        (
                            menu_thread.clone(),
                            f64::from(evt.position.x),
                            f64::from(evt.position.y),
                            notify,
                            archived,
                        ),
                        window,
                        cx,
                    );
                }),
            )
            .flex()
            .items_center()
            .gap(px(8.))
            .when(selected, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .child(div().w(px(3.)).h(px(20.)).rounded_full().bg(primary)),
                )
            })
            .child(leading)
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
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .font_weight(if unread > 0 {
                                        FontWeight::BOLD
                                    } else {
                                        FontWeight::SEMIBOLD
                                    })
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .child(views::text(summary.title)),
                                    )
                                    .when(notify == NotifyMode::Mute, |d| {
                                        d.child(
                                            div()
                                                .id(muted_id)
                                                .test_support()
                                                .flex_none()
                                                .opacity(0.6)
                                                .aria_description("Muted")
                                                .tooltip(|window, cx| {
                                                    Tooltip::element(|_, _| views::text("Muted"))
                                                        .build(window, cx)
                                                })
                                                .child(
                                                    views::extra_icon(AssetIconName::BellOff)
                                                        .with_size(px(14.))
                                                        .text_color(muted),
                                                ),
                                        )
                                    }),
                            )
                            .when(!time.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_size(views::TEXT_CAPTION)
                                        .text_color(muted)
                                        .child(views::text(time)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(views::TEXT_CAPTION)
                                    .text_color(muted)
                                    .truncate()
                                    .when(!preview.is_empty(), |d| d.child(views::text(preview))),
                            )
                            .when(unread > 0, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .min_w(px(18.))
                                        .px(px(6.))
                                        .rounded(px(9.))
                                        .bg(badge_bg)
                                        .text_color(badge_fg)
                                        .text_size(views::TEXT_EYEBROW)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(views::text(unread.to_string())),
                                )
                            }),
                    ),
            )
    }

    /// Renders the scrollable Channels, Direct messages, and Archived groups,
    /// or the not-connected prompt before any node is known.
    fn render_threads(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (has_node, selected, now, threads, has_unread) = {
            let ui = self.ui.read(cx);
            let selected = match &ui.view {
                View::Thread(thread) => Some(thread.clone()),
                _ => None,
            };
            let threads = ui.cached_threads();
            let has_unread = ui.cached_unread_total() > 0;

            (ui.node.is_some(), selected, ui.now, threads, has_unread)
        };
        let (channels, direct): (Vec<_>, Vec<_>) = threads
            .iter()
            .cloned()
            .partition(|t| matches!(t.thread, ThreadId::Channel(_)));
        let (archived, direct): (Vec<_>, Vec<_>) = direct.into_iter().partition(|t| t.archived);
        let archived_count = archived.len();
        let archived_label = if self.show_archived {
            format!("Hide archived ({archived_count})")
        } else {
            format!("Show archived ({archived_count})")
        };
        let channel_rows: Vec<AnyElement> = if has_node {
            channels
                .into_iter()
                .map(|summary| {
                    let is_selected = selected.as_ref() == Some(&summary.thread);

                    self.render_row(summary, is_selected, now, cx)
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        let direct_rows: Vec<AnyElement> = if has_node {
            direct
                .into_iter()
                .map(|summary| {
                    let is_selected = selected.as_ref() == Some(&summary.thread);

                    self.render_row(summary, is_selected, now, cx)
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        let archived_rows: Vec<AnyElement> = if has_node && self.show_archived {
            archived
                .into_iter()
                .map(|summary| {
                    let is_selected = selected.as_ref() == Some(&summary.thread);

                    self.render_row(summary, is_selected, now, cx)
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        let muted = cx.theme().muted_foreground;
        let ui_mark_all = self.ui.clone();
        let ui_add_chan = self.ui.clone();
        let ui_conn_settings = self.ui.clone();

        div()
            .id("threads")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.threads_scroll)
            .px(px(8.))
            .py(px(4.))
            .flex()
            .flex_col()
            .when(has_node, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .pt(px(8.))
                        .pb(px(4.))
                        .child(div().flex_1().child(views::eyebrow("Channels", cx)))
                        .child(views::labelled(
                            Button::new("mark-all-read")
                                .text()
                                .xsmall()
                                .text_size(views::TEXT_CAPTION)
                                .text_color(muted)
                                .label("Mark all read")
                                .disabled(!has_unread)
                                .when(!has_unread, |b| b.tooltip("No unread messages"))
                                .on_click(move |_, _, cx| {
                                    ui_mark_all.update(cx, |ui, cx| ui.mark_all_read(cx));
                                }),
                            "Mark all read",
                        ))
                        .child(views::labelled(
                            Button::new("add-channel")
                                .text()
                                .xsmall()
                                .text_size(views::TEXT_CAPTION)
                                .text_color(muted)
                                .label("+")
                                .tooltip("Add a channel")
                                .on_click(move |_, _, cx| {
                                    ui_add_chan.update(cx, |ui, cx| {
                                        ui.open_settings(SettingsTab::Channels, cx);
                                    });
                                }),
                            "+",
                        )),
                )
                .children(channel_rows)
                .child(
                    div()
                        .flex_none()
                        .px(px(8.))
                        .pt(px(12.))
                        .pb(px(4.))
                        .child(views::eyebrow("Direct messages", cx)),
                )
                .children(direct_rows)
                .when(archived_count > 0, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .px(px(8.))
                            .pt(px(12.))
                            .pb(px(4.))
                            .child(views::labelled(
                                Button::new("toggle-archived")
                                    .text()
                                    .xsmall()
                                    .text_size(views::TEXT_CAPTION)
                                    .text_color(muted)
                                    .label(archived_label.clone())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_archived = !this.show_archived;
                                        cx.notify();
                                    })),
                                archived_label,
                            )),
                    )
                    .when(self.show_archived, |d| d.children(archived_rows))
                })
            })
            .when(!has_node, |d| {
                d.child(
                    div()
                        .id("side-empty")
                        .test_support()
                        .flex_none()
                        .px(px(8.))
                        .py(px(24.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.))
                        .text_color(muted)
                        .child(views::text("Not connected yet"))
                        .child(views::labelled(
                            Button::new("connection-settings")
                                .secondary()
                                .small()
                                .label("Connection settings")
                                .on_click(move |_, _, cx| {
                                    ui_conn_settings.update(cx, |ui, cx| {
                                        ui.open_settings(SettingsTab::Connection, cx);
                                    });
                                }),
                            "Connection settings",
                        )),
                )
            })
            .vertical_scrollbar(&self.threads_scroll)
    }

    /// Renders the Contacts and Settings footer buttons.
    fn render_footer(&self, cx: &App) -> impl IntoElement {
        let view = self.ui.read(cx).view.clone();
        let theme = cx.theme();
        let border = theme.border;
        let contacts_tint = theme.blue;
        let settings_tint = theme.cyan;
        let ui_contacts = self.ui.clone();
        let ui_settings = self.ui.clone();
        let settings_tip = format!("Settings ({})", format::chord(","));

        div()
            .id("side-foot")
            .test_support()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(8.))
            .border_t_1()
            .border_color(border)
            .child(
                views::nav_button(
                    "nav-contacts",
                    "Contacts",
                    matches!(view, View::Contacts),
                    cx,
                )
                .icon(views::extra_icon(AssetIconName::Users).text_color(contacts_tint))
                .on_click(move |_, _, cx| {
                    ui_contacts.update(cx, |ui, cx| {
                        ui.view = View::Contacts;
                        cx.notify();
                    });
                }),
            )
            .child(
                views::nav_button(
                    "nav-settings",
                    "Settings",
                    matches!(view, View::Settings(_)),
                    cx,
                )
                .icon(Icon::new(IconName::Settings).text_color(settings_tint))
                .tooltip(settings_tip)
                .on_click(move |_, _, cx| {
                    ui_settings.update(cx, |ui, cx| {
                        ui.open_settings(SettingsTab::Connection, cx);
                    });
                }),
            )
    }

    /// Renders the open row context menu, if any.
    fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (thread, x, y, current, archived) = self.menu.clone()?;
        let focus_handle = self.menu_focus.as_ref()?.clone();
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let archive_thread = match &thread {
            ThreadId::Contact(_) => Some(thread.clone()),
            ThreadId::Channel(_) => None,
        };
        let modes: &[(&'static str, NotifyMode)] = match thread {
            ThreadId::Channel(_) => &[
                ("Mentions only", NotifyMode::Default),
                ("All messages", NotifyMode::All),
                ("Mute", NotifyMode::Mute),
            ],
            ThreadId::Contact(_) => &[("Notify", NotifyMode::Default), ("Mute", NotifyMode::Mute)],
        };
        // A contact has no "all" mode of its own: it already notifies on every
        // message, so a stored `All` shows as `Notify`.
        let current = match (&thread, current) {
            (ThreadId::Contact(_), NotifyMode::All) => NotifyMode::Default,
            (_, mode) => mode,
        };
        let mut items: Vec<AnyElement> = Vec::new();
        let read_thread = thread.clone();

        items.push(
            menu_button(
                "menu-mark-read",
                "Mark as read",
                false,
                views::extra_icon(AssetIconName::CheckCheck)
                    .with_size(px(14.))
                    .text_color(muted),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.ui.update(cx, |ui, cx| ui.mark_read(&read_thread, cx));
                this.close_menu(window, cx);
            }))
            .into_any_element(),
        );

        let unread_thread = thread.clone();

        items.push(
            menu_button(
                "menu-mark-unread",
                "Mark as unread",
                false,
                views::extra_icon(AssetIconName::Bell)
                    .with_size(px(14.))
                    .text_color(muted),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.mark_unread(&unread_thread, cx));
                this.close_menu(window, cx);
            }))
            .into_any_element(),
        );
        items.push(menu_sep(border));

        for (label, mode) in modes.iter().copied() {
            let checked = mode == current;
            let display = if checked {
                format!("✓ {label}")
            } else {
                label.to_string()
            };
            let mode_icon = match mode {
                NotifyMode::Mute => AssetIconName::BellOff,
                NotifyMode::Default | NotifyMode::All => AssetIconName::Bell,
            };
            let mode_thread = thread.clone();
            let check_id = views::keyed_id("menu-check", label);
            let btn = menu_button(
                views::keyed_id("menu-mode", label),
                display,
                checked,
                views::extra_icon(mode_icon)
                    .with_size(px(14.))
                    .text_color(muted),
            )
            .when(checked, |b| {
                b.child(div().id(check_id).test_support().absolute().size_0())
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.ui
                    .update(cx, |ui, cx| ui.set_notify(&mode_thread, mode, cx));
                this.close_menu(window, cx);
            }));

            items.push(btn.into_any_element());
        }

        if let Some(archive_thread) = archive_thread {
            items.push(menu_sep(border));

            if archived {
                items.push(
                    menu_button(
                        "menu-unarchive",
                        "Unarchive",
                        false,
                        views::extra_icon(AssetIconName::ArchiveRestore)
                            .with_size(px(14.))
                            .text_color(muted),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ui
                            .update(cx, |ui, cx| ui.unarchive(&archive_thread, cx));
                        this.close_menu(window, cx);
                    }))
                    .into_any_element(),
                );
            } else {
                items.push(
                    menu_button(
                        "menu-archive",
                        "Archive",
                        false,
                        views::extra_icon(AssetIconName::Archive)
                            .with_size(px(14.))
                            .text_color(muted),
                    )
                    .tooltip("Hide until the next message; the history stays")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ui.update(cx, |ui, cx| ui.archive(&archive_thread, cx));
                        this.close_menu(window, cx);
                    }))
                    .into_any_element(),
                );
            }
        }

        let sidebar = cx.entity().clone();

        Some(
            views::confirm::context_menu(
                "row-menu",
                PRIORITY_ROW_MENU,
                (x, y),
                &focus_handle,
                move |window, cx| {
                    sidebar.update(cx, |this, cx| this.close_menu(window, cx));
                },
                items,
                cx,
            )
            .into_any_element(),
        )
    }
}

/// Builds the sidebar preview line for `summary`, prefixing the trimmed sender
/// name on channel threads when present.
fn row_preview(summary: &ThreadSummary) -> String {
    let Some(text) = summary.last_text.as_deref() else {
        return String::new();
    };

    if text.is_empty() {
        return String::new();
    }

    if matches!(summary.thread, ThreadId::Channel(_))
        && let Some(sender) = summary.last_sender.as_deref()
        && !sender.trim().is_empty()
    {
        return format!("{}: {text}", sender.trim());
    }

    text.to_string()
}

/// A left-aligned menu item button whose visible text is recorded for UI tests.
fn menu_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    bold: bool,
    icon: Icon,
) -> Button {
    let label: SharedString = label.into();

    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .icon(icon)
        .when(bold, |b| b.font_weight(FontWeight::SEMIBOLD))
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

/// A 1 px horizontal divider between context-menu groups.
fn menu_sep(border: gpui_kit::Hsla) -> AnyElement {
    div().h(px(1.)).my(px(4.)).bg(border).into_any_element()
}

impl Drop for Sidebar {
    fn drop(&mut self) {
        if let Some(handle) = self.menu_focus.take() {
            self.layers.remove(&handle);
        }
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(handle) = &self.menu_focus {
            self.layers.push(PRIORITY_ROW_MENU, handle.clone());
        }

        // Ctrl+F lands here once the box exists, which includes the render
        // that follows opening a collapsed sidebar.
        if self.ui.read(cx).focus_search {
            let ui = self.ui.clone();
            let search_input = self.search_input.clone();

            window.defer(cx, move |window, cx| {
                let should_focus = ui.update(cx, |ui, _| {
                    if ui.focus_search {
                        ui.focus_search = false;
                        true
                    } else {
                        false
                    }
                });

                if should_focus {
                    search_input.update(cx, |input, cx| {
                        input.focus(window, cx);
                        input.select_all(window, cx);
                    });
                }
            });
        }

        let menu = self.render_menu(cx);

        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.render_head(cx))
            .child(self.render_conn_chip(cx))
            .child(self.render_threads(cx))
            .child(self.render_footer(cx))
            .when_some(menu, |d, m| d.child(m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(thread: ThreadId, sender: Option<&str>, text: Option<&str>) -> ThreadSummary {
        ThreadSummary {
            thread,
            title: String::new(),
            last_sender: sender.map(str::to_string),
            last_text: text.map(str::to_string),
            last_at: None,
            unread: 0,
            notify: NotifyMode::Default,
            archived: false,
        }
    }

    mod row_preview {
        use super::*;

        #[test]
        fn should_prefix_trimmed_sender_on_channels_only() {
            assert_eq!(
                row_preview(&summary(ThreadId::Channel(0), Some("Alice"), Some("Hi"))),
                "Alice: Hi"
            );
            assert_eq!(
                row_preview(&summary(
                    ThreadId::Channel(0),
                    Some("  Alice  "),
                    Some("Hi")
                )),
                "Alice: Hi"
            );
            assert_eq!(
                row_preview(&summary(ThreadId::Channel(0), Some(""), Some("Hi"))),
                "Hi"
            );
            assert_eq!(
                row_preview(&summary(ThreadId::Channel(0), Some("   "), Some("Hi"))),
                "Hi"
            );
            assert_eq!(
                row_preview(&summary(ThreadId::Channel(0), None, Some("Hi"))),
                "Hi"
            );
            assert_eq!(
                row_preview(&summary(
                    ThreadId::Contact("a1".repeat(6)),
                    None,
                    Some("Hi")
                )),
                "Hi"
            );
            assert_eq!(
                row_preview(&summary(
                    ThreadId::Contact("a1".repeat(6)),
                    Some("Alice"),
                    Some("Hi")
                )),
                "Hi"
            );
            assert_eq!(
                row_preview(&summary(ThreadId::Channel(0), Some("Alice"), None)),
                ""
            );
            assert_eq!(
                row_preview(&summary(ThreadId::Channel(0), Some("Alice"), Some(""))),
                ""
            );
        }
    }

    mod sidebar_contacts_search_settings_craft {
        use super::*;

        #[test]
        fn battery_icon_tier_maps_all_thresholds() {
            assert_eq!(battery_icon_tier(0), BatteryIconTier::Critical);
            assert_eq!(battery_icon_tier(14), BatteryIconTier::Critical);
            assert_eq!(battery_icon_tier(15), BatteryIconTier::Low);
            assert_eq!(battery_icon_tier(39), BatteryIconTier::Low);
            assert_eq!(battery_icon_tier(40), BatteryIconTier::Medium);
            assert_eq!(battery_icon_tier(74), BatteryIconTier::Medium);
            assert_eq!(battery_icon_tier(75), BatteryIconTier::Full);
            assert_eq!(battery_icon_tier(100), BatteryIconTier::Full);

            assert_eq!(
                BatteryIconTier::Critical.icon(),
                AssetIconName::BatteryWarning
            );
            assert_eq!(BatteryIconTier::Low.icon(), AssetIconName::BatteryLow);
            assert_eq!(BatteryIconTier::Medium.icon(), AssetIconName::BatteryMedium);
            assert_eq!(BatteryIconTier::Full.icon(), AssetIconName::BatteryFull);
        }
    }
}
