//! The Connection tab: transport, target, and the connect buttons.

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    assets::IconName as AssetIconName,
    component::{
        ActiveTheme as _, Disableable as _, IndexPath, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputState},
        radio::{Radio, RadioGroup},
        select::{Select, SelectEvent, SelectState},
        spinner::Spinner,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::config::Transport;
use hedgerow_core::radio::Radio as CoreRadio;
use hedgerow_core::session::{Command, ConnState};

use super::{Draft, NUMBER_INPUT_WIDTH, SelectOption, action_row, row_label, setting_row};
use crate::app::{SettingsTab, Ui, View};
use crate::format;
use crate::views::{
    self,
    input::{Ownership, ValueSync},
};

/// Baud rates offered for a serial port.
const BAUDS: [u32; 8] = [
    9600, 19200, 38400, 57600, 115_200, 230_400, 460_800, 921_600,
];

/// How long a Bluetooth scan listens, in seconds.
const SCAN_SECS: u64 = 5;

/// The tooltip of a scan button in UI-test mode.
const UI_TEST_TITLE: &str = "Unavailable in UI test mode";

/// Transport choices in display order.
const TRANSPORTS: [(Transport, &str); 3] = [
    (Transport::Ble, "Bluetooth"),
    (Transport::Serial, "USB serial"),
    (Transport::Tcp, "TCP"),
];

/// The one-line connection status.
fn status_line(state: &ConnState) -> String {
    match state {
        ConnState::Connected(device) => format!("Connected to {}", device.name),
        ConnState::Connecting => "Connecting…".to_string(),
        ConnState::Failed(reason) => format!("Failed: {reason}"),
        ConnState::Disconnected => "Disconnected".to_string(),
    }
}

/// Builds the serial-port select option list starting with the empty
/// placeholder item followed by `ports`.
fn port_options(ports: &[String]) -> Vec<SelectOption<String>> {
    let mut items = Vec::with_capacity(ports.len() + 1);

    items.push(SelectOption {
        value: String::new(),
        label: "Choose a port…".into(),
    });

    for port in ports {
        items.push(SelectOption {
            value: port.clone(),
            label: port.clone().into(),
        });
    }

    items
}

/// Builds the baud-rate select option list from [`BAUDS`].
fn baud_options() -> Vec<SelectOption<u32>> {
    BAUDS
        .into_iter()
        .map(|baud| SelectOption {
            value: baud,
            label: baud.to_string().into(),
        })
        .collect()
}

/// Transport, target, and auto-connect, edited in the settings [`Draft`], and
/// the buttons that connect and disconnect now. Connect uses the saved
/// settings, so it waits while the draft has changes (`dirty`).
pub struct Connection {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Unsaved configuration draft shared with the settings footer.
    draft: Entity<Draft>,
    /// Bluetooth device names discovered by the latest scan.
    found: Vec<String>,
    /// Whether a Bluetooth scan is currently in flight.
    scanning: bool,
    /// Generation counter guarding late Bluetooth scan completions.
    scan_seq: u64,
    /// Active Bluetooth scan task, cancelled when dropped.
    scan_task: Option<Task<()>>,
    /// Discovered serial port device paths.
    ports: Vec<String>,
    /// Bluetooth device name or address input state.
    ble_device_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `ble_device_input`.
    ble_device_sync: ValueSync,
    /// Serial port dropdown select state.
    serial_port_select: Entity<SelectState<Vec<SelectOption<String>>>>,
    /// Serial port manual path input state.
    serial_path_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `serial_path_input`.
    serial_path_sync: ValueSync,
    /// Serial baud rate dropdown select state.
    baud_select: Entity<SelectState<Vec<SelectOption<u32>>>>,
    /// TCP host input state.
    tcp_host_input: Entity<InputState>,
    /// TCP port text input state.
    tcp_port_input: Entity<InputState>,
    /// Entity and field subscriptions kept alive with this view.
    _subscriptions: Vec<Subscription>,
}

impl Connection {
    /// Creates a fresh Connection tab view initialized from `draft`.
    pub fn new(
        ui: Entity<Ui>,
        draft: Entity<Draft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Connection {
        // Listing ports opens none, but UI-test mode never looks at hardware.
        let ports = if ui.read(cx).ui_test {
            Vec::new()
        } else {
            CoreRadio::serial_ports()
        };
        let (cfg, port_text) = {
            let draft = draft.read(cx);

            (draft.config.connection.clone(), draft.port_text.clone())
        };
        let ble_device_input =
            cx.new(|cx| InputState::new(window, cx).default_value(cfg.ble_device.clone()));
        let serial_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/dev/ttyACM0")
                .default_value(cfg.serial_port.clone())
        });
        let tcp_host_input =
            cx.new(|cx| InputState::new(window, cx).default_value(cfg.tcp_host.clone()));
        let tcp_port_input = cx.new(|cx| InputState::new(window, cx).default_value(port_text));

        let port_items = port_options(&ports);
        let initial_port = port_items
            .iter()
            .position(|opt| opt.value == cfg.serial_port)
            .map(IndexPath::new);
        let serial_port_select =
            cx.new(|cx| SelectState::new(port_items, initial_port, window, cx));

        let baud_items = baud_options();
        let initial_baud = baud_items
            .iter()
            .position(|opt| opt.value == cfg.baud)
            .map(IndexPath::new);
        let baud_select = cx.new(|cx| SelectState::new(baud_items, initial_baud, window, cx));

        let (ble_device_sync, ble_subs) = views::input::observe_value(
            &ble_device_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.draft.update(cx, |draft, cx| {
                    if draft.config.connection.ble_device != value {
                        draft.config.connection.ble_device = value;
                        cx.notify();
                    }
                });
            },
        );
        let (serial_path_sync, serial_path_subs) = views::input::observe_value(
            &serial_path_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, window, cx| {
                this.serial_port_select.update(cx, |select, cx| {
                    select.set_selected_value(&value, window, cx);
                });
                this.draft.update(cx, |draft, cx| {
                    if draft.config.connection.serial_port != value {
                        draft.config.connection.serial_port = value;
                        cx.notify();
                    }
                });
            },
        );
        let (_, tcp_host_subs) = views::input::observe_value(
            &tcp_host_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.draft.update(cx, |draft, cx| {
                    if draft.config.connection.tcp_host != value {
                        draft.config.connection.tcp_host = value;
                        cx.notify();
                    }
                });
            },
        );
        let (_, tcp_port_subs) = views::input::observe_value(
            &tcp_port_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                this.draft.update(cx, |draft, cx| {
                    if draft.port_text != value {
                        draft.port_text = value;
                        cx.notify();
                    }
                });
            },
        );

        let sub_port_select = cx.subscribe_in(
            &serial_port_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<String>>>, window, cx| {
                if let SelectEvent::Confirm(Some(port)) = event {
                    let port = port.clone();

                    this.serial_path_sync.set_value(
                        &this.serial_path_input,
                        port.clone(),
                        window,
                        cx,
                    );
                    this.draft.update(cx, |draft, cx| {
                        if draft.config.connection.serial_port != port {
                            draft.config.connection.serial_port = port;
                            cx.notify();
                        }
                    });
                }
            },
        );
        let sub_baud_select = cx.subscribe_in(
            &baud_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<u32>>>, _, cx| {
                if let SelectEvent::Confirm(Some(baud)) = event {
                    let baud = *baud;

                    this.draft.update(cx, |draft, cx| {
                        if draft.config.connection.baud != baud {
                            draft.config.connection.baud = baud;
                            cx.notify();
                        }
                    });
                }
            },
        );
        let observe_ui = cx.observe(&ui, |_, _, cx| cx.notify());
        let observe_draft = cx.observe(&draft, |_, _, cx| cx.notify());

        let mut subscriptions = vec![observe_ui, observe_draft, sub_port_select, sub_baud_select];

        subscriptions.extend(ble_subs);
        subscriptions.extend(serial_path_subs);
        subscriptions.extend(tcp_host_subs);
        subscriptions.extend(tcp_port_subs);

        Connection {
            ui,
            draft,
            found: Vec::new(),
            scanning: false,
            scan_seq: 0,
            scan_task: None,
            ports,
            ble_device_input,
            ble_device_sync,
            serial_port_select,
            serial_path_input,
            serial_path_sync,
            baud_select,
            tcp_host_input,
            tcp_port_input,
            _subscriptions: subscriptions,
        }
    }

    /// Starts a Bluetooth scan on the tokio runtime held by [`Ui`].
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        if self.ui.read(cx).ui_test || self.scanning {
            return;
        }

        self.scanning = true;
        self.scan_seq += 1;

        let seq = self.scan_seq;
        let runtime = self.ui.read(cx).runtime.clone();

        cx.notify();

        self.scan_task = Some(cx.spawn(async move |this, cx| {
            // Off the UI thread: the scan holds the Bluetooth adapter for seconds.
            let result = runtime.spawn(CoreRadio::scan_ble(SCAN_SECS)).await;

            let _ = this.update(cx, |this, cx| {
                if this.scan_seq != seq
                    || !matches!(
                        this.ui.read(cx).view,
                        View::Settings(SettingsTab::Connection)
                    )
                {
                    return;
                }

                match result {
                    Ok(Ok(names)) => this.found = names,
                    Ok(Err(e)) => this
                        .ui
                        .update(cx, |ui, cx| ui.show_toast(format!("Scan: {e}"), cx)),
                    Err(e) => this
                        .ui
                        .update(cx, |ui, cx| ui.show_toast(format!("Scan: {e}"), cx)),
                }

                this.scanning = false;
                cx.notify();
            });
        }));
    }

    /// Refreshes the discovered serial ports list and reconciles the port
    /// dropdown selection.
    fn rescan_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.read(cx).ui_test {
            return;
        }

        self.ports = CoreRadio::serial_ports();

        let current = self.draft.read(cx).config.connection.serial_port.clone();
        let items = port_options(&self.ports);

        self.serial_port_select.update(cx, |select, cx| {
            select.set_items(items, window, cx);
            select.set_selected_value(&current, window, cx);
        });
        cx.notify();
    }
}

impl Render for Connection {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (ui_test, state, dirty, session) = {
            let ui = self.ui.read(cx);
            let dirty = self.draft.read(cx).is_dirty(&ui.config);

            (ui.ui_test, ui.state.clone(), dirty, ui.session.clone())
        };
        let cfg = self.draft.read(cx).config.connection.clone();
        let scan_title = ui_test.then_some(UI_TEST_TITLE);
        let busy = matches!(state, ConnState::Connected(_) | ConnState::Connecting);
        let connect_title = if dirty {
            Some("Save the changes first")
        } else {
            busy.then_some("Already connected")
        };
        let selected_transport = TRANSPORTS.iter().position(|(t, _)| *t == cfg.transport);
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let muted_surface = theme.muted;
        let primary = theme.primary;
        let (status_bg, status_border, status_fg, status_leading): (
            gpui_kit::Hsla,
            gpui_kit::Hsla,
            gpui_kit::Hsla,
            Option<AnyElement>,
        ) = match &state {
            ConnState::Connected(_) => {
                let pill = format::pill_colors(theme.success, bg);

                (
                    pill.bg,
                    pill.border,
                    pill.fg,
                    Some(
                        views::extra_icon(AssetIconName::CircleCheck)
                            .with_size(px(13.))
                            .text_color(pill.fg)
                            .into_any_element(),
                    ),
                )
            }
            ConnState::Connecting => {
                let pill = format::pill_colors(theme.warning, bg);

                (
                    pill.bg,
                    pill.border,
                    pill.fg,
                    Some(Spinner::new().xsmall().color(pill.fg).into_any_element()),
                )
            }
            ConnState::Failed(_) => {
                let pill = format::pill_colors(theme.danger, bg);

                (
                    pill.bg,
                    pill.border,
                    pill.fg,
                    Some(
                        views::extra_icon(AssetIconName::CircleAlert)
                            .with_size(px(13.))
                            .text_color(pill.fg)
                            .into_any_element(),
                    ),
                )
            }
            ConnState::Disconnected => (muted_surface, border, muted, None),
        };
        let session_connect = session.clone();
        let session_disconnect = session;

        div()
            .id("settings-connection")
            .test_support()
            .flex()
            .flex_col()
            .child(
                setting_row(cx).child(row_label("Transport")).child(
                    RadioGroup::horizontal("transport")
                        .selected_index(selected_transport)
                        .children(TRANSPORTS.into_iter().map(|(_, label)| {
                            Radio::new(label)
                                .small()
                                .accessibility_label(label)
                                .child(views::text(label))
                        }))
                        .on_change(cx.listener(|this, ix: &usize, _, cx| {
                            if let Some((transport, _)) = TRANSPORTS.get(*ix) {
                                let transport = *transport;

                                this.draft.update(cx, |draft, cx| {
                                    if draft.config.connection.transport != transport {
                                        draft.config.connection.transport = transport;
                                        cx.notify();
                                    }
                                });
                            }
                        })),
                ),
            )
            .when(cfg.transport == Transport::Ble, |d| {
                d.child(
                    setting_row(cx)
                        .child(row_label("Name or address"))
                        .child(
                            Input::new(&self.ble_device_input)
                                .id("ble-device")
                                .aria_label("Device name or address")
                                .small()
                                .flex_1()
                                .min_w_0(),
                        )
                        .child(views::labelled(
                            Button::new("ble-scan")
                                .secondary()
                                .small()
                                .h(views::CONTROL_H)
                                .label("Scan")
                                .disabled(ui_test || self.scanning)
                                .when_some(scan_title, |b, tip| b.tooltip(tip))
                                .on_click(cx.listener(|this, _, _, cx| this.start_scan(cx))),
                            "Scan",
                        )),
                )
                .when(self.scanning, |d| {
                    d.child(
                        div()
                            .id("ble-scanning")
                            .test_support()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(10.))
                            .pt(px(2.))
                            .pb(px(4.))
                            .text_size(views::TEXT_CAPTION)
                            .text_color(muted)
                            .child(Spinner::new().xsmall().color(primary))
                            .child(views::text("Scanning…")),
                    )
                })
                .child(
                    div()
                        .id("ble-found-list")
                        .test_support()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .px(px(10.))
                        .children(self.found.iter().cloned().map(|name| {
                            let chosen = name.clone();

                            views::labelled(
                                Button::new(views::keyed_id("ble-found", name.clone()))
                                    .text()
                                    .xsmall()
                                    .text_size(views::TEXT_CAPTION)
                                    .text_color(muted)
                                    .label(name.clone())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.ble_device_sync.set_value(
                                            &this.ble_device_input,
                                            chosen.clone(),
                                            window,
                                            cx,
                                        );
                                        this.draft.update(cx, |draft, cx| {
                                            draft.config.connection.ble_device = chosen.clone();
                                            cx.notify();
                                        });
                                    })),
                                name,
                            )
                        })),
                )
            })
            .when(cfg.transport == Transport::Serial, |d| {
                d.child(
                    setting_row(cx)
                        .child(row_label("Port"))
                        .child(
                            div().flex_1().min_w_0().child(
                                Select::new(&self.serial_port_select)
                                    .id("serial-port")
                                    .accessibility_label("Port")
                                    .placeholder("Choose a port…")
                                    .small()
                                    .w_full(),
                            ),
                        )
                        .child(views::labelled(
                            Button::new("serial-rescan")
                                .secondary()
                                .small()
                                .h(views::CONTROL_H)
                                .label("Rescan")
                                .disabled(ui_test)
                                .when_some(scan_title, |b, tip| b.tooltip(tip))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.rescan_ports(window, cx);
                                })),
                            "Rescan",
                        )),
                )
                .child(
                    setting_row(cx).child(row_label("Or a path")).child(
                        Input::new(&self.serial_path_input)
                            .id("serial-path")
                            .aria_label("Or a path")
                            .small()
                            .flex_1()
                            .min_w_0(),
                    ),
                )
                .child(
                    setting_row(cx).child(row_label("Baud rate")).child(
                        div().flex_1().min_w_0().child(
                            Select::new(&self.baud_select)
                                .id("baud")
                                .accessibility_label("Baud rate")
                                .small()
                                .w_full(),
                        ),
                    ),
                )
            })
            .when(cfg.transport == Transport::Tcp, |d| {
                d.child(
                    setting_row(cx).child(row_label("Host")).child(
                        Input::new(&self.tcp_host_input)
                            .id("tcp-host")
                            .aria_label("Host")
                            .small()
                            .flex_1()
                            .min_w_0(),
                    ),
                )
                .child(
                    setting_row(cx).child(row_label("Port")).child(
                        Input::new(&self.tcp_port_input)
                            .id("tcp-port")
                            .aria_label("Port")
                            .small()
                            .w(px(NUMBER_INPUT_WIDTH)),
                    ),
                )
            })
            .child(
                setting_row(cx).child(views::labelled(
                    Checkbox::new("auto-connect")
                        .small()
                        .label("Connect automatically on start")
                        .checked(cfg.auto_connect)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            let checked = *checked;

                            this.draft.update(cx, |draft, cx| {
                                if draft.config.connection.auto_connect != checked {
                                    draft.config.connection.auto_connect = checked;
                                    cx.notify();
                                }
                            });
                        })),
                    "Connect automatically on start",
                )),
            )
            .child(
                action_row()
                    .child(views::labelled(
                        Button::new("conn-connect")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Connect")
                            .disabled(dirty || busy)
                            .when_some(connect_title, |b, tip| b.tooltip(tip))
                            .on_click(move |_, _, _| {
                                session_connect.send(Command::Connect);
                            }),
                        "Connect",
                    ))
                    .child(views::labelled(
                        Button::new("conn-disconnect")
                            .secondary()
                            .small()
                            .h(views::CONTROL_H)
                            .label("Disconnect")
                            .disabled(!busy)
                            .on_click(move |_, _, _| {
                                session_disconnect.send(Command::Disconnect);
                            }),
                        "Disconnect",
                    )),
            )
            .child(
                div().flex().items_center().child(
                    div()
                        .id("status-line")
                        .test_support()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(10.))
                        .py(px(4.))
                        .rounded_full()
                        .bg(status_bg)
                        .border_1()
                        .border_color(status_border)
                        .text_size(views::TEXT_CAPTION)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(status_fg)
                        .when_some(status_leading, |d, icon| d.child(icon))
                        .child(views::text(status_line(&state))),
                ),
            )
    }
}
