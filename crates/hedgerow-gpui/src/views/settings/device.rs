//! The Device tab: what the radio reports, and the form that changes it.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EntityInputHandler as _, FocusHandle,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, IndexPath, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        select::{Select, SelectEvent, SelectState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use hedgerow_core::Error;
use hedgerow_core::model::DeviceInfo;
use hedgerow_core::radio::DeviceSettings;
use hedgerow_core::session::{Command, ConnState, Guard};

use super::{NUMBER_INPUT_WIDTH, SelectOption, action_row, row_label, setting_row};
use crate::app::{SettingsTab, Ui, View};
use crate::format;
use crate::views::{
    self,
    confirm::{ConfirmProps, Pending},
    input::{Ownership, ValueSync},
    layers::{LayerStack, PRIORITY_SETTINGS},
};

/// The bandwidths the radio supports, in kHz x 1000.
const BANDWIDTHS: [u32; 10] = [
    7_800, 10_400, 15_600, 20_800, 31_250, 41_700, 62_500, 125_000, 250_000, 500_000,
];

/// The advert location policies and their labels.
const ADVERT_LOCATIONS: [(u8, &str); 3] =
    [(0, "Don't share"), (1, "Share"), (2, "Share (preferences)")];

/// The reminder shown when a change affects how radios hear each other.
const RADIO_WARNING: &str = "Radios only hear each other with identical frequency, bandwidth, spreading factor, and coding rate.";

/// Width of labels in the read-only device facts block, in pixels.
const FACT_LABEL_WIDTH: f32 = 110.;

/// Formats a value in thousandths without trailing zeros: 910525 becomes
/// `910.525` (MHz), 62500 becomes `62.5` (kHz), 915000 becomes `915`.
fn freq_to_mhz(freq: u32) -> String {
    let (whole, frac) = (freq / 1000, freq % 1000);

    if frac == 0 {
        return whole.to_string();
    }

    format!("{whole}.{}", format!("{frac:03}").trim_end_matches('0'))
}

/// Parses megahertz with up to three decimals into thousandths:
/// `910.525` becomes 910525 and `915` becomes 915000.
fn freq_from_mhz(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());

    if whole.is_empty() || !digits(whole) || !digits(frac) || (s.contains('.') && frac.is_empty()) {
        return Err("Frequency must be a number in MHz, like 910.525".to_string());
    }

    if frac.len() > 3 {
        return Err("Frequency has at most 3 decimals".to_string());
    }

    let thousandths = format!("{frac:0<3}")
        .parse::<u32>()
        .map_err(|e| e.to_string())?;

    whole
        .parse::<u32>()
        .ok()
        .and_then(|w| w.checked_mul(1000))
        .and_then(|w| w.checked_add(thousandths))
        .ok_or_else(|| "Frequency is too large".to_string())
}

/// The label of an advert location policy.
fn advert_location_label(policy: u8) -> String {
    ADVERT_LOCATIONS
        .iter()
        .find(|(value, _)| *value == policy)
        .map_or_else(
            || format!("Unknown ({policy})"),
            |(_, label)| (*label).to_string(),
        )
}

/// `on` or `off` for a flag.
fn on_off(flag: bool) -> String {
    if flag { "on" } else { "off" }.to_string()
}

/// One `<Field>: <old> → <new>` line per field that differs, in human units.
fn settings_diff(current: &DeviceSettings, desired: &DeviceSettings) -> Vec<String> {
    let mut lines = Vec::new();
    let mut compare = |field: &str, old: String, new: String| {
        if old != new {
            lines.push(format!("{field}: {old} → {new}"));
        }
    };

    compare(
        "Name",
        current.name.trim().to_string(),
        desired.name.trim().to_string(),
    );
    compare(
        "TX power",
        format!("{} dBm", current.tx_power),
        format!("{} dBm", desired.tx_power),
    );
    compare(
        "Frequency",
        format!("{} MHz", freq_to_mhz(current.radio_freq)),
        format!("{} MHz", freq_to_mhz(desired.radio_freq)),
    );
    compare(
        "Bandwidth",
        format!("{} kHz", freq_to_mhz(current.radio_bw)),
        format!("{} kHz", freq_to_mhz(desired.radio_bw)),
    );
    compare(
        "Spreading factor",
        current.sf.to_string(),
        desired.sf.to_string(),
    );
    compare(
        "Coding rate",
        format!("4/{}", current.cr),
        format!("4/{}", desired.cr),
    );
    compare(
        "Add contacts manually",
        on_off(current.manual_add_contacts),
        on_off(desired.manual_add_contacts),
    );
    compare(
        "Advert location",
        advert_location_label(current.adv_loc_policy),
        advert_location_label(desired.adv_loc_policy),
    );
    compare(
        "Multiple acks",
        on_off(current.multi_acks != 0),
        on_off(desired.multi_acks != 0),
    );

    lines
}

/// Whether `desired` changes a parameter the other radios must match.
fn radio_changed(current: &DeviceSettings, desired: &DeviceSettings) -> bool {
    (current.radio_freq, current.radio_bw, current.sf, current.cr)
        != (desired.radio_freq, desired.radio_bw, desired.sf, desired.cr)
}

/// What a device report says about its settings, with the name trimmed the
/// way [`settings_diff`] and the core compare it.
fn settings_of(info: &DeviceInfo) -> DeviceSettings {
    let mut settings = DeviceSettings::from_device(info);

    settings.name = settings.name.trim().to_string();

    settings
}

/// What the Apply dialog will send, and the device settings its lines were
/// computed from.
#[derive(Clone, Debug, PartialEq)]
struct ApplyPlan {
    /// The settings to send.
    wanted: DeviceSettings,
    /// The device settings `lines` is the diff against.
    from: DeviceSettings,
    /// The device report `from` was taken from, untouched, for the
    /// session's check that the radio still has these settings.
    snapshot: DeviceSettings,
    /// The confirmation text.
    lines: Vec<String>,
}

/// The settings the form asks for: `form` with the numbers as typed and the
/// name trimmed.
fn form_settings(form: &DeviceSettings, power: &str, freq: &str) -> Result<DeviceSettings, String> {
    let tx_power = power
        .trim()
        .parse()
        .map_err(|_| "TX power must be a whole number of dBm".to_string())?;

    Ok(DeviceSettings {
        tx_power,
        radio_freq: freq_from_mhz(freq)?,
        name: form.name.trim().to_string(),
        ..form.clone()
    })
}

/// The message of a validation error, without the error class.
fn problem_text(error: Error) -> String {
    match error {
        Error::Invalid(message) => message,
        other => other.to_string(),
    }
}

/// The device report to show: the live one when connected, else the last
/// stored one for the node.
pub(super) fn current_device(ui: &Ui) -> Option<DeviceInfo> {
    if let ConnState::Connected(device) = &ui.state {
        return Some(device.clone());
    }

    let node = ui.node.as_deref()?;

    ui.store.device(node).unwrap_or_else(|e| {
        tracing::warn!("read device: {e}");
        None
    })
}

/// Builds the bandwidth list containing [`BANDWIDTHS`] plus `current` if it is
/// not one of the standard values.
fn bandwidth_values(current: u32) -> Vec<u32> {
    let mut bandwidths = BANDWIDTHS.to_vec();

    if !bandwidths.contains(&current) {
        bandwidths.push(current);
    }

    bandwidths
}

/// Builds select options for the given bandwidth values.
fn bandwidth_options(values: &[u32]) -> Vec<SelectOption<u32>> {
    values
        .iter()
        .map(|&bw| SelectOption {
            value: bw,
            label: format!("{} kHz", freq_to_mhz(bw)).into(),
        })
        .collect()
}

/// Builds select options for spreading factors 5 through 12.
fn sf_options() -> Vec<SelectOption<u8>> {
    (5u8..=12)
        .map(|sf| SelectOption {
            value: sf,
            label: sf.to_string().into(),
        })
        .collect()
}

/// Builds select options for coding rates 4/5 through 4/8.
fn cr_options() -> Vec<SelectOption<u8>> {
    (5u8..=8)
        .map(|cr| SelectOption {
            value: cr,
            label: format!("4/{cr}").into(),
        })
        .collect()
}

/// Builds select options for advert location policies.
fn location_options() -> Vec<SelectOption<u8>> {
    ADVERT_LOCATIONS
        .into_iter()
        .map(|(value, label)| SelectOption {
            value,
            label: label.into(),
        })
        .collect()
}

/// One label and value line of the read-only device facts block.
fn fact_row(label: &str, value: String, extra: Option<AnyElement>, cx: &App) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;

    div()
        .flex()
        .items_baseline()
        .gap(px(10.))
        .child(
            div()
                .flex_none()
                .w(px(FACT_LABEL_WIDTH))
                .text_color(muted)
                .child(views::text(label)),
        )
        .child(div().min_w_0().child(views::text(value)))
        .when_some(extra, |d, el| d.child(el))
}

/// Section subheading (`h3`) inside the Device tab.
fn section_heading(title: &str) -> impl IntoElement {
    div()
        .mt(px(18.))
        .mb(px(6.))
        .text_size(views::TEXT_BODY)
        .font_weight(FontWeight::SEMIBOLD)
        .child(views::text(title))
}

/// The Device tab container: keys a [`DeviceView`] by `info.node_id` so the
/// form and its confirmation dialog belong to one radio and start fresh
/// whenever another node is shown.
pub struct Device {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Shell root focus handle restored when a confirmation closes.
    shell_focus: FocusHandle,
    /// Mounted device form and the `node_id` it belongs to.
    child: Option<(String, Entity<DeviceView>)>,
    /// Subscription observing [`Ui`] for node and connection changes.
    _subscription: Subscription,
}

impl Device {
    /// Creates the Device tab container and mounts a [`DeviceView`] if a
    /// device snapshot is available.
    pub fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Device {
        let child = current_device(ui.read(cx)).map(|info| {
            let node_id = info.node_id.clone();
            let view = cx.new(|cx| {
                DeviceView::new(
                    ui.clone(),
                    layers.clone(),
                    shell_focus.clone(),
                    info,
                    window,
                    cx,
                )
            });

            (node_id, view)
        });
        let subscription = cx.observe_in(&ui, window, |this, _, window, cx| {
            this.sync_child(window, cx);
            cx.notify();
        });

        Device {
            ui,
            layers,
            shell_focus,
            child,
            _subscription: subscription,
        }
    }

    /// Keeps `self.child` mounted for the active node id and remounts it
    /// whenever the node changes so edits never cross radios.
    fn sync_child(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = current_device(self.ui.read(cx)) else {
            if let Some((_, old)) = self.child.take()
                && old.read(cx).clear_layers()
            {
                self.layers.apply_net(&self.shell_focus, window, cx);
            }

            return;
        };

        if self.child.as_ref().map(|(id, _)| id.as_str()) != Some(info.node_id.as_str()) {
            let had_layer = self
                .child
                .take()
                .is_some_and(|(_, old)| old.read(cx).clear_layers());

            if had_layer {
                self.layers.apply_net(&self.shell_focus, window, cx);
            }

            let node_id = info.node_id.clone();
            let view = cx.new(|cx| {
                DeviceView::new(
                    self.ui.clone(),
                    self.layers.clone(),
                    self.shell_focus.clone(),
                    info,
                    window,
                    cx,
                )
            });

            self.child = Some((node_id, view));
        }
    }

    /// Removes any open confirmation layer handle from the shared
    /// [`LayerStack`] and returns whether one was present.
    pub fn clear_layers(&self, cx: &App) -> bool {
        self.child
            .as_ref()
            .is_some_and(|(_, view)| view.read(cx).clear_layers())
    }
}

impl Render for Device {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_child(window, cx);

        if let Some((_, view)) = &self.child {
            return view.clone().into_any_element();
        }

        let muted = cx.theme().muted_foreground;

        div()
            .id("device-empty")
            .test_support()
            .px(px(10.))
            .pt(px(2.))
            .pb(px(4.))
            .text_size(views::TEXT_CAPTION)
            .text_color(muted)
            .child(views::text("Connect to a radio to see its settings"))
            .into_any_element()
    }
}

/// Text field values retained solely because the field held keyboard focus
/// when a clean device report refreshed the form.
#[derive(Default)]
struct SkippedFields {
    /// Displayed `name_input` text when a clean report skipped writing it.
    name: Option<String>,
    /// Displayed `power_input` text when a clean report skipped writing it.
    power: Option<String>,
    /// Displayed `freq_input` text when a clean report skipped writing it.
    freq: Option<String>,
}

impl SkippedFields {
    /// Whether any text field holds a pre-report display value waiting for
    /// blur catch-up or an explicit revert.
    fn any(&self) -> bool {
        self.name.is_some() || self.power.is_some() || self.freq.is_some()
    }

    /// Clears all skipped-field markers.
    fn clear(&mut self) {
        self.name = None;
        self.power = None;
        self.freq = None;
    }
}

/// The read-only report and the settings form for one radio (`node_id`).
struct DeviceView {
    /// Shared application state.
    ui: Entity<Ui>,
    /// Shared layer stack for the focus net.
    layers: LayerStack,
    /// Shell root focus handle restored when the confirmation closes.
    shell_focus: FocusHandle,
    /// The radio this form was created for.
    node_id: String,
    /// Latest device snapshot observed for `node_id`.
    info: DeviceInfo,
    /// Current edited settings (numbers and name mirrored from inputs).
    form: DeviceSettings,
    /// TX power field text, as typed.
    power: String,
    /// Frequency field text in MHz, as typed.
    freq: String,
    /// Last baseline settings from the radio, used to decide whether the form
    /// is clean when a fresh report arrives.
    base: DeviceSettings,
    /// Displayed field values left untouched solely because they held focus
    /// during a clean report refresh.
    skipped: SkippedFields,
    /// Pending apply confirmation bound to `node_id`.
    pending: Option<Pending<ApplyPlan>>,
    /// Focus handle for the open confirmation dialog, dropped when closed.
    pending_focus: Option<FocusHandle>,
    /// Monotonic counter identifying the current confirmation opening.
    pending_gen: u64,
    /// Whether a next-frame device-report sync callback is already queued.
    report_sync_queued: bool,
    /// Whether a next-frame blur catch-up callback is already queued.
    blur_sync_queued: bool,
    /// Whether a next-frame disconnect-close callback is already queued.
    pending_close_queued: bool,
    /// Device name text field state.
    name_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `name_input`.
    name_sync: ValueSync,
    /// TX power text field state.
    power_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `power_input`.
    power_sync: ValueSync,
    /// Frequency text field state.
    freq_input: Entity<InputState>,
    /// Sync handle for programmatic replacements on `freq_input`.
    freq_sync: ValueSync,
    /// Bandwidth select state.
    bw_select: Entity<SelectState<Vec<SelectOption<u32>>>>,
    /// Bandwidth values currently loaded into `bw_select`.
    bw_values: Vec<u32>,
    /// Spreading factor select state.
    sf_select: Entity<SelectState<Vec<SelectOption<u8>>>>,
    /// Coding rate select state.
    cr_select: Entity<SelectState<Vec<SelectOption<u8>>>>,
    /// Advert location policy select state.
    loc_select: Entity<SelectState<Vec<SelectOption<u8>>>>,
    /// Subscriptions to `ui` and all kit form fields.
    _subscriptions: Vec<Subscription>,
}

impl DeviceView {
    /// Creates a fresh device form initialized from `info`.
    fn new(
        ui: Entity<Ui>,
        layers: LayerStack,
        shell_focus: FocusHandle,
        info: DeviceInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DeviceView {
        let start = settings_of(&info);
        let power = start.tx_power.to_string();
        let freq = freq_to_mhz(start.radio_freq);
        let name_input = cx.new(|cx| InputState::new(window, cx).default_value(start.name.clone()));
        let power_input = cx.new(|cx| InputState::new(window, cx).default_value(power.clone()));
        let freq_input = cx.new(|cx| InputState::new(window, cx).default_value(freq.clone()));

        let bw_values = bandwidth_values(start.radio_bw);
        let bw_items = bandwidth_options(&bw_values);
        let bw_ix = bw_values
            .iter()
            .position(|&bw| bw == start.radio_bw)
            .map(IndexPath::new);
        let bw_select = cx.new(|cx| SelectState::new(bw_items, bw_ix, window, cx));

        let sf_items = sf_options();
        let sf_ix = sf_items
            .iter()
            .position(|opt| opt.value == start.sf)
            .map(IndexPath::new);
        let sf_select = cx.new(|cx| SelectState::new(sf_items, sf_ix, window, cx));

        let cr_items = cr_options();
        let cr_ix = cr_items
            .iter()
            .position(|opt| opt.value == start.cr)
            .map(IndexPath::new);
        let cr_select = cx.new(|cx| SelectState::new(cr_items, cr_ix, window, cx));

        let loc_items = location_options();
        let loc_ix = loc_items
            .iter()
            .position(|opt| opt.value == start.adv_loc_policy)
            .map(IndexPath::new);
        let loc_select = cx.new(|cx| SelectState::new(loc_items, loc_ix, window, cx));

        let (name_sync, name_subs) = views::input::observe_value(
            &name_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                let cleared = this.skipped.name.take().is_some();

                if this.form.name != value || cleared {
                    this.form.name = value;
                    cx.notify();
                }
            },
        );
        let (power_sync, power_subs) = views::input::observe_value(
            &power_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                let cleared = this.skipped.power.take().is_some();

                if this.power != value || cleared {
                    this.power = value;
                    cx.notify();
                }
            },
        );
        let (freq_sync, freq_subs) = views::input::observe_value(
            &freq_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this, value, _, cx| {
                let cleared = this.skipped.freq.take().is_some();

                if this.freq != value || cleared {
                    this.freq = value;
                    cx.notify();
                }
            },
        );
        let blur_name = cx.subscribe_in(
            &name_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    this.reconcile_name_on_blur(window, cx);
                }
            },
        );
        let blur_power = cx.subscribe_in(
            &power_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    this.reconcile_power_on_blur(window, cx);
                }
            },
        );
        let blur_freq = cx.subscribe_in(
            &freq_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    this.reconcile_freq_on_blur(window, cx);
                }
            },
        );

        let sub_bw = cx.subscribe_in(
            &bw_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<u32>>>, _, cx| {
                if let SelectEvent::Confirm(Some(bw)) = event
                    && this.form.radio_bw != *bw
                {
                    this.form.radio_bw = *bw;
                    cx.notify();
                }
            },
        );
        let sub_sf = cx.subscribe_in(
            &sf_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<u8>>>, _, cx| {
                if let SelectEvent::Confirm(Some(sf)) = event
                    && this.form.sf != *sf
                {
                    this.form.sf = *sf;
                    cx.notify();
                }
            },
        );
        let sub_cr = cx.subscribe_in(
            &cr_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<u8>>>, _, cx| {
                if let SelectEvent::Confirm(Some(cr)) = event
                    && this.form.cr != *cr
                {
                    this.form.cr = *cr;
                    cx.notify();
                }
            },
        );
        let sub_loc = cx.subscribe_in(
            &loc_select,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption<u8>>>, _, cx| {
                if let SelectEvent::Confirm(Some(policy)) = event
                    && this.form.adv_loc_policy != *policy
                {
                    this.form.adv_loc_policy = *policy;
                    cx.notify();
                }
            },
        );
        let observe_ui = cx.observe(&ui, |_, _, cx| cx.notify());

        let mut subscriptions = vec![
            observe_ui, sub_bw, sub_sf, sub_cr, sub_loc, blur_name, blur_power, blur_freq,
        ];

        subscriptions.extend(name_subs);
        subscriptions.extend(power_subs);
        subscriptions.extend(freq_subs);

        DeviceView {
            ui,
            layers,
            shell_focus,
            node_id: info.node_id.clone(),
            info,
            form: start.clone(),
            power,
            freq,
            base: start,
            skipped: SkippedFields::default(),
            pending: None,
            pending_focus: None,
            pending_gen: 0,
            report_sync_queued: false,
            blur_sync_queued: false,
            pending_close_queued: false,
            name_input,
            name_sync,
            power_input,
            power_sync,
            freq_input,
            freq_sync,
            bw_select,
            bw_values,
            sf_select,
            cr_select,
            loc_select,
            _subscriptions: subscriptions,
        }
    }

    /// Removes any open confirmation focus handle from [`LayerStack`] and
    /// reports whether one was active.
    fn clear_layers(&self) -> bool {
        if let Some(handle) = &self.pending_focus {
            self.layers.remove(handle);

            return true;
        }

        false
    }

    /// Closes the active apply confirmation, removes its layer handle, and
    /// restores focus via [`LayerStack::apply_net`].
    fn close_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = None;

        if let Some(handle) = self.pending_focus.take() {
            self.layers.remove(&handle);
            self.layers.apply_net(&self.shell_focus, window, cx);
        }

        cx.notify();
    }

    /// Replaces the form's state and all kit input/select values with `target`.
    fn apply_form_values(
        &mut self,
        target: DeviceSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let power = target.tx_power.to_string();
        let freq = freq_to_mhz(target.radio_freq);

        self.skipped.clear();
        self.name_sync
            .set_value(&self.name_input, target.name.clone(), window, cx);
        self.power_sync
            .set_value(&self.power_input, power.clone(), window, cx);
        self.freq_sync
            .set_value(&self.freq_input, freq.clone(), window, cx);

        let next_bw_values = bandwidth_values(target.radio_bw);

        if next_bw_values != self.bw_values {
            let items = bandwidth_options(&next_bw_values);

            self.bw_values = next_bw_values;
            self.bw_select
                .update(cx, |select, cx| select.set_items(items, window, cx));
        }

        self.bw_select.update(cx, |select, cx| {
            select.set_selected_value(&target.radio_bw, window, cx);
        });
        self.sf_select.update(cx, |select, cx| {
            select.set_selected_value(&target.sf, window, cx);
        });
        self.cr_select.update(cx, |select, cx| {
            select.set_selected_value(&target.cr, window, cx);
        });
        self.loc_select.update(cx, |select, cx| {
            select.set_selected_value(&target.adv_loc_policy, window, cx);
        });

        self.power = power;
        self.freq = freq;
        self.form = target;
    }

    /// Refreshes the form's state and unfocused kit fields from a newer radio
    /// report `target`. Any text field holding keyboard focus is left untouched
    /// so text under the user's cursor or active IME composition is preserved,
    /// while recording its retained display value for blur catch-up without
    /// counting it as a user edit.
    fn refresh_form_values(
        &mut self,
        target: DeviceSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let power = target.tx_power.to_string();
        let freq = freq_to_mhz(target.radio_freq);
        let name_focused = self.name_input.focus_handle(cx).is_focused(window);
        let power_focused = self.power_input.focus_handle(cx).is_focused(window);
        let freq_focused = self.freq_input.focus_handle(cx).is_focused(window);

        if name_focused {
            let live = self.name_input.read(cx).value().to_string();

            self.skipped.name = (live != target.name).then_some(live);
        } else {
            self.skipped.name = None;
            self.name_sync
                .set_value(&self.name_input, target.name.clone(), window, cx);
        }

        if power_focused {
            let live = self.power_input.read(cx).value().to_string();

            self.skipped.power = (live != power).then_some(live);
        } else {
            self.skipped.power = None;
            self.power_sync
                .set_value(&self.power_input, power.clone(), window, cx);
        }

        if freq_focused {
            let live = self.freq_input.read(cx).value().to_string();

            self.skipped.freq = (live != freq).then_some(live);
        } else {
            self.skipped.freq = None;
            self.freq_sync
                .set_value(&self.freq_input, freq.clone(), window, cx);
        }

        let next_bw_values = bandwidth_values(target.radio_bw);

        if next_bw_values != self.bw_values {
            let items = bandwidth_options(&next_bw_values);

            self.bw_values = next_bw_values;
            self.bw_select
                .update(cx, |select, cx| select.set_items(items, window, cx));
        }

        self.bw_select.update(cx, |select, cx| {
            select.set_selected_value(&target.radio_bw, window, cx);
        });
        self.sf_select.update(cx, |select, cx| {
            select.set_selected_value(&target.sf, window, cx);
        });
        self.cr_select.update(cx, |select, cx| {
            select.set_selected_value(&target.cr, window, cx);
        });
        self.loc_select.update(cx, |select, cx| {
            select.set_selected_value(&target.adv_loc_policy, window, cx);
        });

        self.power = power;
        self.freq = freq;
        self.form = target;
    }

    /// Returns a text field's effective value when checking whether the form is
    /// clean: an untouched display value retained solely because of focus counts
    /// as `baseline`, while edited or IME-composing text returns its live value.
    fn effective_field_value(
        skipped: &Option<String>,
        input: &Entity<InputState>,
        baseline: String,
        window: &mut Window,
        cx: &mut App,
    ) -> String {
        let live = input.read(cx).value().to_string();
        let composing = input.update(cx, |state, cx| {
            state.marked_text_range(window, cx).is_some()
        });

        if !composing && skipped.as_deref() == Some(live.as_str()) {
            baseline
        } else {
            live
        }
    }

    /// Reconciles one skipped text field on blur or before applying. If the
    /// field still holds the exact untouched display value retained at skip
    /// time and has no active IME composition, writes `latest` through `sync`
    /// without echoing an edit. Otherwise preserves the live text in `draft`.
    fn reconcile_skipped_field(
        skipped: &mut Option<String>,
        input: &Entity<InputState>,
        sync: &ValueSync,
        draft: &mut String,
        latest: String,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(kept) = skipped.take() else {
            return false;
        };

        let live = input.read(cx).value().to_string();
        let composing = input.update(cx, |state, cx| {
            state.marked_text_range(window, cx).is_some()
        });

        if !composing && live == kept {
            sync.set_value(input, latest.clone(), window, cx);
            *draft = latest;
        } else {
            *draft = live;
        }

        true
    }

    /// Catches `name_input` up to the latest report when it blurs untouched.
    fn reconcile_name_on_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Self::reconcile_skipped_field(
            &mut self.skipped.name,
            &self.name_input,
            &self.name_sync,
            &mut self.form.name,
            self.base.name.clone(),
            window,
            cx,
        ) {
            cx.notify();
        }
    }

    /// Catches `power_input` up to the latest report when it blurs untouched.
    fn reconcile_power_on_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Self::reconcile_skipped_field(
            &mut self.skipped.power,
            &self.power_input,
            &self.power_sync,
            &mut self.power,
            self.base.tx_power.to_string(),
            window,
            cx,
        ) {
            cx.notify();
        }
    }

    /// Catches `freq_input` up to the latest report when it blurs untouched.
    fn reconcile_freq_on_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Self::reconcile_skipped_field(
            &mut self.skipped.freq,
            &self.freq_input,
            &self.freq_sync,
            &mut self.freq,
            freq_to_mhz(self.base.radio_freq),
            window,
            cx,
        ) {
            cx.notify();
        }
    }

    /// Whether any skipped text field no longer holds keyboard focus.
    fn has_unfocused_skipped(&self, window: &Window, cx: &App) -> bool {
        (self.skipped.name.is_some() && !self.name_input.focus_handle(cx).is_focused(window))
            || (self.skipped.power.is_some()
                && !self.power_input.focus_handle(cx).is_focused(window))
            || (self.skipped.freq.is_some() && !self.freq_input.focus_handle(cx).is_focused(window))
    }

    /// Reconciles every skipped text field that no longer holds keyboard focus.
    fn reconcile_unfocused_skipped(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;

        if !self.name_input.focus_handle(cx).is_focused(window) {
            changed |= Self::reconcile_skipped_field(
                &mut self.skipped.name,
                &self.name_input,
                &self.name_sync,
                &mut self.form.name,
                self.base.name.clone(),
                window,
                cx,
            );
        }

        if !self.power_input.focus_handle(cx).is_focused(window) {
            changed |= Self::reconcile_skipped_field(
                &mut self.skipped.power,
                &self.power_input,
                &self.power_sync,
                &mut self.power,
                self.base.tx_power.to_string(),
                window,
                cx,
            );
        }

        if !self.freq_input.focus_handle(cx).is_focused(window) {
            changed |= Self::reconcile_skipped_field(
                &mut self.skipped.freq,
                &self.freq_input,
                &self.freq_sync,
                &mut self.freq,
                freq_to_mhz(self.base.radio_freq),
                window,
                cx,
            );
        }

        if changed {
            cx.notify();
        }
    }

    /// Builds an [`ApplyPlan`] from the live connected device and the current
    /// field entities, then opens the confirmation layer.
    fn open_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Everything is read now, not at render: the dialog's lines must
        // describe the radio as it is when Apply is clicked.
        let ConnState::Connected(device) = self.ui.read(cx).state.clone() else {
            return;
        };

        let from = settings_of(&device);

        Self::reconcile_skipped_field(
            &mut self.skipped.name,
            &self.name_input,
            &self.name_sync,
            &mut self.form.name,
            from.name.clone(),
            window,
            cx,
        );
        Self::reconcile_skipped_field(
            &mut self.skipped.power,
            &self.power_input,
            &self.power_sync,
            &mut self.power,
            from.tx_power.to_string(),
            window,
            cx,
        );
        Self::reconcile_skipped_field(
            &mut self.skipped.freq,
            &self.freq_input,
            &self.freq_sync,
            &mut self.freq,
            freq_to_mhz(from.radio_freq),
            window,
            cx,
        );

        self.form.name = self.name_input.read(cx).value().to_string();
        self.power = self.power_input.read(cx).value().to_string();
        self.freq = self.freq_input.read(cx).value().to_string();

        let Ok(wanted) = form_settings(&self.form, &self.power, &self.freq) else {
            return;
        };
        let mut lines = settings_diff(&from, &wanted);

        if radio_changed(&from, &wanted) {
            lines.push(RADIO_WARNING.to_string());
        }

        let shown = self.node_id.clone();
        let pending = self.ui.update(cx, |ui, cx| {
            Pending::open(
                ui,
                &shown,
                ApplyPlan {
                    wanted,
                    from,
                    snapshot: DeviceSettings::from_device(&device),
                    lines,
                },
                cx,
            )
        });

        if let Some(pending) = pending {
            if let Some(old) = self.pending_focus.take() {
                self.layers.remove(&old);
            }

            let handle = cx.focus_handle();

            self.pending_gen += 1;
            self.layers.push(PRIORITY_SETTINGS, handle.clone());
            window.focus(&handle, cx);
            self.pending = Some(pending);
            self.pending_focus = Some(handle);
            cx.notify();
        }
    }

    /// Resets the form back to the radio's current settings.
    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = settings_of(&self.info);

        self.apply_form_values(current, window, cx);
        cx.notify();
    }
}

impl Drop for DeviceView {
    fn drop(&mut self) {
        if let Some(handle) = self.pending_focus.take() {
            self.layers.remove(&handle);
        }
    }
}

impl Render for DeviceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(handle) = &self.pending_focus {
            self.layers.push(PRIORITY_SETTINGS, handle.clone());
        }

        let (state, info) = {
            let ui = self.ui.read(cx);
            let live = current_device(ui).filter(|d| d.node_id == self.node_id);

            (ui.state.clone(), live.unwrap_or_else(|| self.info.clone()))
        };

        self.info = info.clone();

        // A new report of this node replaces the form after the frame, unless
        // the user has unapplied edits. It also closes an open dialog: its
        // lines describe a diff against settings the radio no longer has.
        let latest = settings_of(&info);

        if latest != self.base && !self.report_sync_queued {
            self.report_sync_queued = true;

            let weak = cx.entity().downgrade();
            let expected_node = self.node_id.clone();

            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.report_sync_queued = false;

                    if this.node_id != expected_node
                        || !matches!(this.ui.read(cx).view, View::Settings(SettingsTab::Device))
                    {
                        return;
                    }

                    let Some(live) =
                        current_device(this.ui.read(cx)).filter(|d| d.node_id == expected_node)
                    else {
                        return;
                    };
                    let latest = settings_of(&live);

                    if this.base == latest {
                        return;
                    }

                    if this
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.action.from != latest)
                    {
                        this.close_pending(window, cx);
                    }

                    let live_name = Self::effective_field_value(
                        &this.skipped.name,
                        &this.name_input,
                        this.base.name.clone(),
                        window,
                        cx,
                    );
                    let live_power = Self::effective_field_value(
                        &this.skipped.power,
                        &this.power_input,
                        this.base.tx_power.to_string(),
                        window,
                        cx,
                    );
                    let live_freq = Self::effective_field_value(
                        &this.skipped.freq,
                        &this.freq_input,
                        freq_to_mhz(this.base.radio_freq),
                        window,
                        cx,
                    );
                    let live_form = DeviceSettings {
                        name: live_name,
                        ..this.form.clone()
                    };
                    let clean =
                        form_settings(&live_form, &live_power, &live_freq) == Ok(this.base.clone());

                    this.base = latest.clone();
                    this.info = live;

                    if clean {
                        this.refresh_form_values(latest, window, cx);
                    }

                    cx.notify();
                });
            });
        }

        // Catch up any skipped field that lost focus without emitting a focus
        // listener blur event (for example while the window was inactive).
        if self.has_unfocused_skipped(window, cx) && !self.blur_sync_queued {
            self.blur_sync_queued = true;

            let weak = cx.entity().downgrade();
            let expected_node = self.node_id.clone();

            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.blur_sync_queued = false;

                    if this.node_id != expected_node
                        || !matches!(this.ui.read(cx).view, View::Settings(SettingsTab::Device))
                    {
                        return;
                    }

                    this.reconcile_unfocused_skipped(window, cx);
                });
            });
        }

        // Clear the confirmation after the frame whenever the session leaves
        // the connection it was opened on, so a single render after disconnect
        // still shows the disabled confirm button before closing.
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.is_current(&state))
            && !self.pending_close_queued
        {
            self.pending_close_queued = true;

            let weak = cx.entity().downgrade();
            let expected_node = self.node_id.clone();
            let expected_gen = self.pending_gen;

            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.pending_close_queued = false;

                    if this.node_id == expected_node
                        && this.pending_gen == expected_gen
                        && matches!(this.ui.read(cx).view, View::Settings(SettingsTab::Device))
                        && this.pending.is_some()
                    {
                        this.close_pending(window, cx);
                    }
                });
            });
        }

        let connected = matches!(state, ConnState::Connected(_));
        let title = if connected {
            None
        } else {
            Some("Not connected")
        };
        let current = latest;
        let wanted = form_settings(&self.form, &self.power, &self.freq);
        let problem = match &wanted {
            Err(e) => Some(e.clone()),
            Ok(w) => w.validate(&info).err().map(problem_text),
        };
        let dirty = wanted.as_ref().map_or(true, |w| *w != current);
        let can_apply = connected && dirty && problem.is_none();
        let can_revert = dirty || self.skipped.any();

        let battery = info.battery_mv.map_or("Unknown".to_string(), |mv| {
            format!("{mv} mV · {}%", format::battery_percent(mv))
        });
        let max_contacts = match info.max_contacts {
            Some(255) => "≥255".to_string(),
            Some(n) => n.to_string(),
            None => "Unknown".to_string(),
        };
        let unknown = |v: &Option<String>| v.clone().unwrap_or_else(|| "Unknown".to_string());
        let firmware = match (&info.firmware, &info.fw_build) {
            (Some(version), Some(build)) => format!("{version} ({build})"),
            (version, _) => unknown(version),
        };
        let theme = cx.theme();
        let secondary = theme.secondary;
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let ui_copy = self.ui.clone();
        let key_copy = info.node_id.clone();
        let copy_button = views::labelled(
            Button::new("dev-copy-key")
                .text()
                .xsmall()
                .text_size(views::TEXT_CAPTION)
                .text_color(muted)
                .label("Copy")
                .on_click(move |_, _, cx| {
                    ui_copy.update(cx, |ui, cx| ui.copy(&key_copy, cx));
                }),
            "Copy",
        )
        .into_any_element();
        let command = |cmd: Command| {
            let (ui, node) = (self.ui.clone(), self.node_id.clone());

            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                ui.read(cx).send_guarded(&node, Guard::Node, cmd.clone());
            }
        };
        let confirm_layer: Option<AnyElement> =
            if let (Some(plan), Some(focus_handle)) = (&self.pending, &self.pending_focus) {
                let plan_confirm = plan.clone();
                let view_confirm = cx.entity().clone();
                let view_cancel = cx.entity().clone();

                Some(
                    views::confirm::confirm(
                        ConfirmProps {
                            scope_id: "layer-settings".into(),
                            priority: PRIORITY_SETTINGS,
                            title: "Apply settings".to_string(),
                            lines: plan.action.lines.clone(),
                            confirm_label: "Apply".to_string(),
                            needs_connection: true,
                        },
                        &self.ui,
                        focus_handle,
                        move |window, cx| {
                            let plan_confirm = plan_confirm.clone();

                            view_confirm.update(cx, |this, cx| {
                                this.close_pending(window, cx);
                                this.ui.update(cx, |ui, cx| {
                                    // Send only what the lines described: same radio, same
                                    // settings as when they were computed, still valid.
                                    let Some(device) = plan_confirm.device(&ui.state) else {
                                        ui.show_cancelled(cx);

                                        return;
                                    };

                                    if settings_of(&device) != plan_confirm.action.from
                                        || plan_confirm.action.wanted.validate(&device).is_err()
                                    {
                                        ui.show_cancelled(cx);

                                        return;
                                    }

                                    plan_confirm.send(
                                        ui,
                                        Guard::Device(plan_confirm.action.snapshot.clone()),
                                        Command::ApplySettings(plan_confirm.action.wanted.clone()),
                                    );
                                });
                            });
                        },
                        move |window, cx| {
                            view_cancel.update(cx, |this, cx| this.close_pending(window, cx));
                        },
                        cx,
                    )
                    .into_any_element(),
                )
            } else {
                None
            };

        div()
            .id("settings-device")
            .test_support()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("device-facts")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(views::RADIUS_CONTROL)
                    .bg(secondary)
                    .child(fact_row("Name", info.name.clone(), None, cx))
                    .child(fact_row("Model", unknown(&info.model), None, cx))
                    .child(fact_row("Firmware", firmware, None, cx))
                    .child(fact_row(
                        "Public key",
                        info.node_id.clone(),
                        Some(copy_button),
                        cx,
                    ))
                    .child(fact_row("Battery", battery, None, cx))
                    .child(fact_row("Max contacts", max_contacts, None, cx))
                    .child(fact_row(
                        "Max channels",
                        info.max_channels
                            .map_or("Unknown".to_string(), |n| n.to_string()),
                        None,
                        cx,
                    )),
            )
            .child(section_heading("Settings"))
            .child(
                setting_row(cx).child(row_label("Name")).child(
                    Input::new(&self.name_input)
                        .id("dev-name")
                        .aria_label("Name")
                        .small()
                        .flex_1()
                        .min_w_0(),
                ),
            )
            .child(
                setting_row(cx)
                    .child(row_label("TX power"))
                    .child(
                        Input::new(&self.power_input)
                            .id("dev-power")
                            .aria_label("TX power")
                            .small()
                            .w(px(NUMBER_INPUT_WIDTH)),
                    )
                    .child(div().text_color(muted).child(views::text("dBm"))),
            )
            .child(
                setting_row(cx)
                    .child(row_label("Frequency"))
                    .child(
                        Input::new(&self.freq_input)
                            .id("dev-freq")
                            .aria_label("Frequency")
                            .small()
                            .w(px(NUMBER_INPUT_WIDTH)),
                    )
                    .child(div().text_color(muted).child(views::text("MHz"))),
            )
            .child(
                setting_row(cx).child(row_label("Bandwidth")).child(
                    div().flex_1().min_w_0().child(
                        Select::new(&self.bw_select)
                            .id("dev-bw")
                            .accessibility_label("Bandwidth")
                            .small()
                            .w_full(),
                    ),
                ),
            )
            .child(
                setting_row(cx).child(row_label("Spreading factor")).child(
                    div().flex_1().min_w_0().child(
                        Select::new(&self.sf_select)
                            .id("dev-sf")
                            .accessibility_label("Spreading factor")
                            .small()
                            .w_full(),
                    ),
                ),
            )
            .child(
                setting_row(cx).child(row_label("Coding rate")).child(
                    div().flex_1().min_w_0().child(
                        Select::new(&self.cr_select)
                            .id("dev-cr")
                            .accessibility_label("Coding rate")
                            .small()
                            .w_full(),
                    ),
                ),
            )
            .child(
                setting_row(cx).child(views::labelled(
                    Checkbox::new("dev-manual-add")
                        .small()
                        .label("Add contacts manually")
                        .checked(self.form.manual_add_contacts)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.form.manual_add_contacts = *checked;
                            cx.notify();
                        })),
                    "Add contacts manually",
                )),
            )
            .child(
                setting_row(cx).child(row_label("Advert location")).child(
                    div().flex_1().min_w_0().child(
                        Select::new(&self.loc_select)
                            .id("dev-loc")
                            .accessibility_label("Advert location")
                            .small()
                            .w_full(),
                    ),
                ),
            )
            .child(
                setting_row(cx).child(views::labelled(
                    Checkbox::new("dev-multi-acks")
                        .small()
                        .label("Multiple acks")
                        .checked(self.form.multi_acks != 0)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.form.multi_acks = u8::from(*checked);
                            cx.notify();
                        })),
                    "Multiple acks",
                )),
            )
            .child(
                action_row()
                    .child(views::labelled(
                        Button::new("dev-apply")
                            .primary()
                            .small()
                            .label("Apply")
                            .disabled(!can_apply)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_apply(window, cx);
                            })),
                        "Apply",
                    ))
                    .child(views::labelled(
                        Button::new("dev-revert")
                            .secondary()
                            .small()
                            .label("Revert")
                            .disabled(!can_revert)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.revert(window, cx);
                            })),
                        "Revert",
                    )),
            )
            .when_some(problem, |d, problem| {
                d.child(
                    div()
                        .id("device-error")
                        .test_support()
                        .px(px(10.))
                        .py(px(2.))
                        .text_size(views::TEXT_CAPTION)
                        .text_color(danger)
                        .child(views::text(problem)),
                )
            })
            .child(section_heading("Radio"))
            .child(
                action_row()
                    .child(views::labelled(
                        Button::new("dev-send-advert")
                            .secondary()
                            .small()
                            .label("Send advert")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(command(Command::SendAdvert { flood: false })),
                        "Send advert",
                    ))
                    .child(views::labelled(
                        Button::new("dev-send-flood-advert")
                            .secondary()
                            .small()
                            .label("Send flood advert")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(command(Command::SendAdvert { flood: true })),
                        "Send flood advert",
                    ))
                    .child(views::labelled(
                        Button::new("dev-sync-clock")
                            .secondary()
                            .small()
                            .label("Sync clock")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(command(Command::SyncClock)),
                        "Sync clock",
                    ))
                    .child(views::labelled(
                        Button::new("dev-refresh")
                            .secondary()
                            .small()
                            .label("Refresh")
                            .disabled(!connected)
                            .when_some(title, |b, tip| b.tooltip(tip))
                            .on_click(command(Command::Refresh)),
                        "Refresh",
                    )),
            )
            .when_some(confirm_layer, |d, layer| d.child(layer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plausible device setup.
    fn settings() -> DeviceSettings {
        DeviceSettings {
            name: "Demo Node".to_string(),
            tx_power: 22,
            radio_freq: 910_525,
            radio_bw: 62_500,
            sf: 7,
            cr: 5,
            manual_add_contacts: false,
            adv_loc_policy: 0,
            multi_acks: 0,
        }
    }

    mod freq_to_mhz {
        use super::*;

        #[test]
        fn should_put_the_decimal_point_after_the_megahertz() {
            assert_eq!(freq_to_mhz(910_525), "910.525");
        }

        #[test]
        fn should_keep_leading_zeros_of_the_fraction() {
            assert_eq!(freq_to_mhz(433_005), "433.005");
        }

        #[test]
        fn should_drop_a_zero_fraction_and_trailing_zeros() {
            assert_eq!(freq_to_mhz(915_000), "915");
            assert_eq!(freq_to_mhz(62_500), "62.5");
        }
    }

    mod freq_from_mhz {
        use super::*;

        #[test]
        fn should_read_three_decimals() {
            assert_eq!(freq_from_mhz("910.525"), Ok(910_525));
        }

        #[test]
        fn should_read_fewer_decimals_and_whole_numbers() {
            assert_eq!(freq_from_mhz("915"), Ok(915_000));
            assert_eq!(freq_from_mhz(" 868.1 "), Ok(868_100));
            assert_eq!(freq_from_mhz("433.05"), Ok(433_050));
        }

        #[test]
        fn should_reject_more_than_three_decimals() {
            assert!(freq_from_mhz("910.5251").is_err());
        }

        #[test]
        fn should_reject_text_that_is_not_a_plain_decimal() {
            for text in [
                "", ".", "abc", "9x0", "-915", "1e3", "915.", ".5", "1.2.3", "99999999",
            ] {
                assert!(freq_from_mhz(text).is_err(), "{text:?}");
            }
        }
    }

    mod settings_diff {
        use super::*;

        #[test]
        fn should_be_empty_when_nothing_changed() {
            assert!(settings_diff(&settings(), &settings()).is_empty());
        }

        #[test]
        fn should_name_the_field_and_both_values_in_human_units() {
            let desired = DeviceSettings {
                tx_power: 20,
                radio_freq: 915_000,
                radio_bw: 125_000,
                ..settings()
            };

            assert_eq!(
                settings_diff(&settings(), &desired),
                [
                    "TX power: 22 dBm → 20 dBm",
                    "Frequency: 910.525 MHz → 915 MHz",
                    "Bandwidth: 62.5 kHz → 125 kHz",
                ]
            );
        }

        #[test]
        fn should_describe_flags_coding_rate_and_location() {
            let desired = DeviceSettings {
                cr: 6,
                manual_add_contacts: true,
                adv_loc_policy: 2,
                multi_acks: 1,
                ..settings()
            };

            assert_eq!(
                settings_diff(&settings(), &desired),
                [
                    "Coding rate: 4/5 → 4/6",
                    "Add contacts manually: off → on",
                    "Advert location: Don't share → Share (preferences)",
                    "Multiple acks: off → on",
                ]
            );
        }

        #[test]
        fn should_ignore_whitespace_around_the_name() {
            let desired = DeviceSettings {
                name: " Demo Node ".to_string(),
                ..settings()
            };

            assert!(settings_diff(&settings(), &desired).is_empty());
        }
    }

    mod radio_changed {
        use super::*;

        #[test]
        fn should_be_true_for_each_radio_parameter() {
            for desired in [
                DeviceSettings {
                    radio_freq: 915_000,
                    ..settings()
                },
                DeviceSettings {
                    radio_bw: 125_000,
                    ..settings()
                },
                DeviceSettings {
                    sf: 8,
                    ..settings()
                },
                DeviceSettings {
                    cr: 6,
                    ..settings()
                },
            ] {
                assert!(radio_changed(&settings(), &desired), "{desired:?}");
            }
        }

        #[test]
        fn should_be_false_for_name_power_and_flags() {
            let desired = DeviceSettings {
                name: "Other".to_string(),
                tx_power: 10,
                manual_add_contacts: true,
                adv_loc_policy: 1,
                multi_acks: 1,
                ..settings()
            };

            assert!(!radio_changed(&settings(), &desired));
        }
    }

    mod form_settings {
        use super::*;

        #[test]
        fn should_apply_the_typed_numbers() {
            let wanted = form_settings(&settings(), " 17 ", "915.5").unwrap();

            assert_eq!((wanted.tx_power, wanted.radio_freq), (17, 915_500));
        }

        #[test]
        fn should_report_a_power_that_is_not_a_number() {
            assert!(form_settings(&settings(), "", "915").is_err());
            assert!(form_settings(&settings(), "high", "915").is_err());
        }
    }
}
