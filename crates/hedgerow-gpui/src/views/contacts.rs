//! The contact list: search, kind filter, per-contact actions, and the
//! import and export dialogs.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, RenderOnce, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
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

use crate::app::{Ui, connected_node};
use crate::format;
use crate::views::{
    self,
    confirm::{ConfirmProps, Pending},
    input::Ownership,
    layers::{LayerStack, PRIORITY_EXPORT, PRIORITY_IMPORT, PRIORITY_REMOVE_CONTACT},
};

/// The filter chips, in display order.
const KIND_CHIPS: [(Option<ContactKind>, &str); 5] = [
    (None, "All"),
    (Some(ContactKind::Chat), "Chat"),
    (Some(ContactKind::Repeater), "Repeater"),
    (Some(ContactKind::Room), "Room"),
    (Some(ContactKind::Sensor), "Sensor"),
];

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

/// Keeps the contacts of `kind` (any kind for `None`) whose name contains
/// `query`, ignoring case, or whose public key starts with it.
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
/// scroll handle, import dialog, and pending contact removal confirmation.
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
    /// Selected contact kind filter, or `None` for all kinds.
    kind: Option<ContactKind>,
    /// Pending import dialog binding, cleared if the session leaves its radio.
    importing: Option<Pending<()>>,
    /// Mounted import dialog view entity while `importing` is `Some`.
    import_dialog: Option<Entity<ImportDialog>>,
    /// Pending contact removal confirmation, cleared if the session leaves its
    /// radio.
    removing: Option<Pending<Contact>>,
    /// Focus handle for the active removal confirmation, dropped when closed.
    remove_focus: Option<FocusHandle>,
    /// Scroll handle for the contacts list.
    scroll: ScrollHandle,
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
        let (_, search_subs) = views::input::observe_value(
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
            kind: None,
            importing: None,
            import_dialog: None,
            removing: None,
            remove_focus: None,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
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

        let (node, all, now) = {
            let ui = self.ui.read(cx);
            // The radio these buttons were drawn for; the session refuses a
            // command whose radio has changed since.
            let node = connected_node(&ui.state);
            let all = match &ui.node {
                Some(shown) => ui.store.contacts(shown).unwrap_or_else(|e| {
                    tracing::warn!("list contacts: {e}");
                    Vec::new()
                }),
                None => Vec::new(),
            };

            (node, all, ui.now)
        };
        let connected = node.is_some();
        let title = needs_connection(connected);
        let visible = filter_contacts(&all, &self.query, self.kind);
        let detail = contact_count(visible.len(), all.len());
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let list_active = theme.list_active;
        let primary = theme.primary;
        let send = |command: Command| {
            let (ui, node) = (self.ui.clone(), node.clone());

            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(node) = &node {
                    ui.read(cx).send_guarded(node, Guard::Node, command.clone());
                }
            }
        };
        let node_import = node.clone();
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
                    views::confirm::confirm(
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
        let empty = visible.is_empty();
        let empty_text = if all.is_empty() {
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
                    ),
            )
            .child(
                div()
                    .id("contacts-toolbar")
                    .test_support()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .px(views::GUTTER)
                    .py(px(10.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Input::new(&self.search_input)
                            .id("contact-search")
                            .aria_label("Search by name or key")
                            .small()
                            .w(px(220.)),
                    )
                    .children(KIND_CHIPS.into_iter().map(|(chip, label)| {
                        let active = self.kind == chip;
                        let count = filter_contacts(&all, "", chip).len();

                        Button::new(views::keyed_id("kind-chip", label))
                            .secondary()
                            .outline()
                            .small()
                            .rounded(px(14.))
                            .selected(active)
                            .when(active, |b| {
                                b.bg(list_active)
                                    .border_color(primary)
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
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
                                            .text_color(muted)
                                            .child(views::text(count.to_string())),
                                    ),
                            )
                    }))
                    .child(div().flex_1())
                    .child(views::labelled(
                        Button::new("contact-import")
                            .secondary()
                            .small()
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
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .vertical_scrollbar(&self.scroll)
                    .px(views::GUTTER)
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .when(empty, |d| {
                        d.child(
                            div()
                                .id("contacts-empty")
                                .test_support()
                                .m_auto()
                                .p(px(24.))
                                .text_color(muted)
                                .child(views::text(empty_text)),
                        )
                    })
                    .when(!empty, |d| {
                        d.child(
                            div()
                                .id("contacts-table-head")
                                .test_support()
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
                                .child(div().w(px(70.)).flex_none().child(views::text("Kind")))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(120.))
                                        .truncate()
                                        .child(views::text("Name")),
                                )
                                .child(div().w(px(110.)).flex_none().child(views::text("Key")))
                                .child(
                                    div()
                                        .w(px(60.))
                                        .flex_none()
                                        .flex()
                                        .justify_end()
                                        .child(views::text("Path")),
                                )
                                .child(
                                    div()
                                        .w(px(70.))
                                        .flex_none()
                                        .flex()
                                        .justify_end()
                                        .child(views::text("Heard")),
                                ),
                        )
                        .children(visible.into_iter().map(|contact| ContactRow {
                            ui: self.ui.clone(),
                            contact,
                            now,
                            node: node.clone(),
                            on_remove: Rc::clone(&on_remove),
                        }))
                    }),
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
        let key = public_key.clone();
        let reset_key = public_key.clone();
        let ui_message = ui.clone();
        let ui_share = ui.clone();
        let ui_reset = ui;
        let node_share = node.clone();
        let node_reset = node.clone();
        let node_remove = node;
        let thread = ThreadId::Contact(prefix.clone());
        let theme = cx.theme();
        let border = theme.border;
        let hover_bg = theme.list_hover;
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let kind_label = contact.kind.label();
        let path_label = format::path_label(contact.path_len);
        let no_path = contact.path_len == -1;
        let name = contact.name.clone();
        let removed = contact;

        div()
            .id(views::keyed_id("contact-row", public_key.clone()))
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .min_h(views::ROW_H)
            .border_b_1()
            .border_color(border)
            .hover(move |s| s.bg(hover_bg))
            .child(
                div()
                    .w(px(70.))
                    .flex_none()
                    .text_size(views::TEXT_CAPTION)
                    .text_color(muted)
                    .child(views::text(kind_label)),
            )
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
                    .font_family(mono)
                    .text_size(views::TEXT_CAPTION)
                    .text_color(muted)
                    .child(views::text(prefix)),
            )
            .child(
                div()
                    .w(px(60.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .text_size(views::TEXT_CAPTION)
                    .text_color(muted)
                    .child(views::text(path_label)),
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
                    .flex()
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
}
