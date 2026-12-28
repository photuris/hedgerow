//! The settings view: a tab list on the left, the selected tab's panel on
//! the right, and a footer that saves or drops the config draft.
//!
//! Settings that live in `config.toml` (the Connection tab) edit one draft
//! shared by every tab; Save validates, writes, applies, and closes. Settings
//! that live on the radio (Device, Channels) act at once, behind their own
//! confirmations.

pub mod channels;
pub mod connection;
pub mod device;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        select::SelectItem,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative,
};
use hedgerow_core::config::{Config, Transport};
use hedgerow_core::session::Command;

use self::channels::Channels;
use self::connection::Connection;
use self::device::Device;
use crate::app::{Close, SettingsTab, Ui, View};
use crate::views::{self, layers::LayerStack};

/// Width of the left settings tab navigation rail, in pixels.
const NAV_WIDTH: f32 = 180.;

/// Maximum width of the settings content column, in pixels.
const PAGE_MAX_WIDTH: f32 = 760.;

/// Fixed width of field labels in settings rows, in pixels.
pub(super) const LABEL_WIDTH: f32 = 150.;

/// Width of compact numeric text inputs in settings rows, in pixels.
pub(super) const NUMBER_INPUT_WIDTH: f32 = 110.;

/// The tabs in display order.
const TABS: [SettingsTab; 3] = [
    SettingsTab::Connection,
    SettingsTab::Device,
    SettingsTab::Channels,
];

/// The label of a tab.
fn tab_label(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::Connection => "Connection",
        SettingsTab::Device => "Device",
        SettingsTab::Channels => "Channels",
    }
}

fn tab_icon(tab: SettingsTab) -> AssetIconName {
    match tab {
        SettingsTab::Connection => AssetIconName::Plug,
        SettingsTab::Device => AssetIconName::SlidersHorizontal,
        SettingsTab::Channels => AssetIconName::Hash,
    }
}

/// An option in a settings [`gpui_kit::component::select::Select`] whose
/// display title and dropdown row draw through [`views::text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectOption<V: Clone + PartialEq> {
    /// Underlying typed option value.
    pub(super) value: V,
    /// Human-readable label shown in the trigger and dropdown.
    pub(super) label: SharedString,
}

impl<V: Clone + PartialEq> SelectItem for SelectOption<V> {
    type Value = V;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(views::text(self.label.clone()).into_any_element())
    }

    fn render(&self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        views::text(self.label.clone())
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// Builds a rounded settings row container matching the settings form layout.
pub(super) fn setting_row(cx: &App) -> gpui_kit::Div {
    let bg = cx.theme().secondary;

    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .min_h(views::ROW_H)
        .py(px(6.))
        .mb(px(4.))
        .rounded(views::RADIUS_CONTROL)
        .bg(bg)
}

/// Builds a fixed-width field label for the start of a [`setting_row`].
pub(super) fn row_label(label: impl Into<SharedString>) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(LABEL_WIDTH))
        .max_w(relative(0.4))
        .child(views::text(label))
}

/// Builds an action button strip inside a settings panel.
pub(super) fn action_row() -> gpui_kit::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .my(px(8.))
}

/// The config edits not yet saved. The TCP port is kept as typed, so an
/// invalid one is reported on Save instead of being lost.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// The config as edited.
    pub config: Config,
    /// The TCP port field, as typed.
    pub port_text: String,
}

impl Draft {
    /// A draft of `saved`.
    fn new(saved: &Config) -> Draft {
        Draft {
            config: saved.clone(),
            port_text: saved.connection.tcp_port.to_string(),
        }
    }

    /// The config this draft would save over `saved`: the edited connection,
    /// everything else (the sidebar width the divider writes) as saved now.
    ///
    /// # Errors
    ///
    /// Returns the message to show when the TCP port is not a number. The
    /// port field is only on screen for TCP; for the other transports the
    /// last valid port stays in the config.
    pub(super) fn resolve(&self, saved: &Config) -> Result<Config, String> {
        let mut connection = self.config.connection.clone();

        if connection.transport == Transport::Tcp {
            connection.tcp_port = self
                .port_text
                .trim()
                .parse()
                .map_err(|_| "The TCP port must be a number from 0 to 65535".to_string())?;
        }

        Ok(Config {
            connection,
            ..saved.clone()
        })
    }

    /// Whether the draft differs from `saved`. An unparsable port counts as
    /// a change, so Save can report it.
    pub fn is_dirty(&self, saved: &Config) -> bool {
        !matches!(self.resolve(saved), Ok(c) if c == *saved)
    }
}

/// The settings view entity: owns the shared [`Draft`], footer error text,
/// active tab subview, and scroll state. Dropped whenever another view
/// replaces Settings so reopening starts from the saved config.
pub struct Settings {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for confirmations owned by settings tabs.
    layers: LayerStack,
    /// Shell root focus handle restored when a confirmation closes.
    shell_focus: FocusHandle,
    /// Focus handle for the settings container so Escape closes from it.
    focus_handle: FocusHandle,
    /// Shared unsaved configuration draft edited by the Connection tab.
    draft: Entity<Draft>,
    /// Validation or persistence error shown in the footer, if any.
    error: Option<String>,
    /// Connection tab view entity, mounted while `SettingsTab::Connection` is
    /// selected.
    connection: Option<Entity<Connection>>,
    /// Device tab view entity, mounted while `SettingsTab::Device` is selected.
    pub(crate) device: Option<Entity<Device>>,
    /// Channels tab view entity, mounted while `SettingsTab::Channels` is
    /// selected.
    channels: Option<Entity<Channels>>,
    /// Scroll handle for the settings content page.
    scroll: ScrollHandle,
    /// Subscriptions to `ui` and `draft`.
    _subscriptions: Vec<Subscription>,
}

impl Settings {
    /// Creates a fresh Settings view entity initialized from `ui.config`.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Settings {
        let saved = ui.read(cx).config.clone();
        let draft = cx.new(|_| Draft::new(&saved));
        let tab = Self::active_tab(&ui, cx);
        let connection = (tab == SettingsTab::Connection)
            .then(|| cx.new(|cx| Connection::new(ui.clone(), draft.clone(), window, cx)));
        let device = (tab == SettingsTab::Device).then(|| {
            cx.new(|cx| Device::new(ui.clone(), layers.clone(), shell_focus.clone(), window, cx))
        });
        let channels = (tab == SettingsTab::Channels).then(|| {
            cx.new(|cx| Channels::new(ui.clone(), layers.clone(), shell_focus.clone(), window, cx))
        });
        let observe_ui = cx.observe_in(&ui, window, |this, _, window, cx| {
            this.sync_tab(window, cx);
            cx.notify();
        });
        let observe_draft = cx.observe(&draft, |_, _, cx| cx.notify());

        Settings {
            ui,
            layers,
            shell_focus,
            focus_handle: cx.focus_handle(),
            draft,
            error: None,
            connection,
            device,
            channels,
            scroll: ScrollHandle::new(),
            _subscriptions: vec![observe_ui, observe_draft],
        }
    }

    /// Reads the currently selected settings tab from `ui`.
    fn active_tab(ui: &Entity<Ui>, cx: &App) -> SettingsTab {
        match ui.read(cx).view {
            View::Settings(tab) => tab,
            _ => SettingsTab::Connection,
        }
    }

    /// Keeps only the active tab's child view entity mounted, dropping the
    /// others so local tab state starts fresh on re-entry while `draft` stays.
    fn sync_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = Self::active_tab(&self.ui, cx);

        if tab == SettingsTab::Connection {
            if self.connection.is_none() {
                self.connection =
                    Some(cx.new(|cx| {
                        Connection::new(self.ui.clone(), self.draft.clone(), window, cx)
                    }));
            }
        } else {
            self.connection = None;
        }

        if tab == SettingsTab::Device {
            if self.device.is_none() {
                self.device = Some(cx.new(|cx| {
                    Device::new(
                        self.ui.clone(),
                        self.layers.clone(),
                        self.shell_focus.clone(),
                        window,
                        cx,
                    )
                }));
            }
        } else if let Some(device) = self.device.take()
            && device.read(cx).clear_layers(cx)
        {
            self.layers.apply_net(&self.shell_focus, window, cx);
        }

        if tab == SettingsTab::Channels {
            if self.channels.is_none() {
                self.channels = Some(cx.new(|cx| {
                    Channels::new(
                        self.ui.clone(),
                        self.layers.clone(),
                        self.shell_focus.clone(),
                        window,
                        cx,
                    )
                }));
            }
        } else if let Some(channels) = self.channels.take()
            && channels.read(cx).clear_layers()
        {
            self.layers.apply_net(&self.shell_focus, window, cx);
        }
    }

    /// Removes any open confirmation layer handles owned by settings tabs from
    /// the shared [`LayerStack`] immediately before dropping this view.
    pub fn clear_layers(&self, cx: &App) {
        if let Some(device) = &self.device {
            device.read(cx).clear_layers(cx);
        }

        if let Some(channels) = &self.channels {
            channels.read(cx).clear_layers();
        }
    }

    /// Validates, persists (unless in UI-test mode), applies, and closes the
    /// settings view.
    fn save(&mut self, cx: &mut Context<Self>) {
        let saved = self.ui.read(cx).config.clone();
        let config = match self.draft.read(cx).resolve(&saved) {
            Ok(config) => config,
            Err(e) => {
                self.error = Some(e);
                cx.notify();

                return;
            }
        };

        // UI-test mode never writes the user's files.
        if !self.ui.read(cx).ui_test
            && let Err(e) = config.save()
        {
            self.error = Some(format!("Could not save the settings: {e}"));
            cx.notify();

            return;
        }

        self.error = None;
        self.ui.update(cx, |ui, cx| {
            ui.session
                .send(Command::Reconfigure(config.connection.clone()));
            ui.config = config;
            ui.close_settings(cx);
        });
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_tab(window, cx);

        let tab = Self::active_tab(&self.ui, cx);
        let (ui_test, dirty, compact) = {
            let ui = self.ui.read(cx);
            let dirty = self.draft.read(cx).is_dirty(&ui.config);
            let left = if ui.sidebar_open {
                px(ui.sidebar_width as f32)
            } else {
                views::TRAY_GAP
            };
            let pane_width = window.viewport_size().width - left - views::TRAY_GAP - px(2.);

            (ui.ui_test, dirty, pane_width < px(NAV_WIDTH + 360.))
        };
        let theme = cx.theme();
        let sidebar_bg = theme.sidebar;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let ui_close = self.ui.clone();
        let page_content: AnyElement = match tab {
            SettingsTab::Connection => self
                .connection
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            SettingsTab::Device => self
                .device
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            SettingsTab::Channels => self
                .channels
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
        };

        div()
            .id("settings")
            .test_support()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Close, _, cx| {
                this.ui.update(cx, |ui, cx| ui.close_settings(cx));
            }))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(compact, |d| d.flex_col())
                    .child(
                        div()
                            .id("settings-nav")
                            .test_support()
                            .flex_none()
                            .flex()
                            .when(!compact, |d| d.w(px(NAV_WIDTH)).flex_col().border_r_1())
                            .when(compact, |d| d.flex_wrap().border_b_1())
                            .gap(px(2.))
                            .p(px(8.))
                            .bg(sidebar_bg)
                            .border_color(border)
                            .children(TABS.into_iter().map(|t| {
                                let label = tab_label(t);
                                let ui_tab = self.ui.clone();

                                views::nav_button(
                                    views::keyed_id("settings-tab", label),
                                    label,
                                    views::extra_icon(tab_icon(t)),
                                    t == tab,
                                    cx,
                                )
                                .when(compact, |b| b.w_auto().flex_grow(1.))
                                .on_click(move |_, _, cx| {
                                    ui_tab.update(cx, |ui, cx| {
                                        ui.view = View::Settings(t);
                                        cx.notify();
                                    });
                                })
                            })),
                    )
                    .child(
                        div()
                            .id("settings-body")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("settings-page")
                                    .test_support()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .p(views::GUTTER)
                                    .child(
                                        div()
                                            .w_full()
                                            .max_w(px(PAGE_MAX_WIDTH))
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .id("settings-heading")
                                                    .test_support()
                                                    .mb(px(8.))
                                                    .line_height(px(20.))
                                                    .text_size(views::TEXT_TITLE)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(views::text(tab_label(tab))),
                                            )
                                            .child(page_content),
                                    )
                                    .vertical_scrollbar(&self.scroll),
                            ),
                    ),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(
                    div()
                        .id("settings-error")
                        .test_support()
                        .flex_none()
                        .px(views::GUTTER)
                        .py(px(8.))
                        .text_size(views::TEXT_CAPTION)
                        .text_color(danger)
                        .child(views::text(err)),
                )
            })
            .child(
                div()
                    .id("settings-foot")
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(views::GUTTER)
                    .py(px(8.))
                    .border_t_1()
                    .border_color(border)
                    .when(ui_test, |d| {
                        d.child(
                            div()
                                .id("settings-ui-test")
                                .test_support()
                                .text_size(views::TEXT_CAPTION)
                                .text_color(muted)
                                .child(views::text("UI test mode")),
                        )
                    })
                    .child(div().flex_1())
                    .child(views::labelled(
                        Button::new("settings-close")
                            .small()
                            .h(views::CONTROL_H)
                            .label("Close")
                            .on_click(move |_, _, cx| {
                                ui_close.update(cx, |ui, cx| ui.close_settings(cx));
                            }),
                        "Close",
                    ))
                    .child(views::labelled(
                        Button::new("settings-save")
                            .primary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Save")
                            .disabled(!dirty)
                            .when(!dirty, |b| b.tooltip("No changes to save"))
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                        "Save",
                    )),
            )
    }
}
