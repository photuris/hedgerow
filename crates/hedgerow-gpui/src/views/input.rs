//! Shared value-forwarding helpers for kit single-line and multi-line text
//! fields so both committed edits and marked IME composition text reach the
//! app, while pending notifications from before an authoritative replacement or
//! a different form opening are dropped instead of overwriting newer state.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, Context, Entity, Subscription, Window,
    component::input::{InputEvent, InputState, TextareaState},
};

/// Ownership state of an observed [`InputState`] when a queued change event or
/// entity notification runs.
pub enum Ownership {
    /// The input still owns the app field; forward its whole value when it
    /// differs from the last seen string.
    Current,
    /// An authoritative replacement superseded the input's text; replace the
    /// input with this string and drop the stale value without forwarding it.
    Replace(String),
    /// The input belongs to a closed or superseded opening; drop the pending
    /// notification without touching app state.
    #[allow(dead_code, reason = "used by dialog text fields")]
    Stale,
}

/// Syncs programmatic replacements into an observed [`InputState`] so
/// [`observe_value`] records the new string and never echoes it back.
#[derive(Clone)]
pub struct ValueSync {
    /// The string last observed or written for this input.
    last: Rc<RefCell<String>>,
}

impl ValueSync {
    /// Replaces `input`'s text with `text` and records `text` as the last
    /// observed value so the replacement's own change and entity notifications
    /// do not forward back to the app.
    pub fn set_value(
        &self,
        input: &Entity<InputState>,
        text: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        *self.last.borrow_mut() = text.clone();

        if input.read(cx).value().as_str() != text {
            input.update(cx, |state, cx| {
                state.set_value(text, window, cx);
            });
        }
    }

    /// Replaces `textarea`'s text with `text` and records `text` as the last
    /// observed value so the replacement's own change and entity notifications
    /// do not forward back to the app.
    pub fn set_textarea_value(
        &self,
        textarea: &Entity<TextareaState>,
        text: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        *self.last.borrow_mut() = text.clone();

        if textarea.read(cx).value().as_str() != text {
            textarea.update(cx, |state, cx| {
                state.set_value(text, window, cx);
            });
        }
    }
}

/// Subscribes to [`InputEvent::Change`] and observes `input` so both committed
/// edits and marked IME composition text (which notifies [`InputState`]
/// without emitting `InputEvent::Change`) call `on_value` with the input's
/// full current string whenever it changes and `ownership` reports
/// [`Ownership::Current`].
///
/// When `ownership` reports [`Ownership::Replace`], the helper applies the
/// replacement through [`ValueSync::set_value`] and drops the stale value.
/// When `ownership` reports [`Ownership::Stale`], the helper drops the
/// notification without calling `on_value`.
pub fn observe_value<V: 'static>(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<V>,
    ownership: impl Fn(&mut V, &mut Context<V>) -> Ownership + 'static,
    on_value: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
) -> (ValueSync, Vec<Subscription>) {
    let last = Rc::new(RefCell::new(input.read(cx).value().to_string()));
    let sync = ValueSync {
        last: Rc::clone(&last),
    };
    let ownership = Rc::new(ownership);
    let on_value = Rc::new(on_value);
    let sync_sub = sync.clone();
    let own_sub = Rc::clone(&ownership);
    let cb_sub = Rc::clone(&on_value);
    let sub = cx.subscribe_in(
        input,
        window,
        move |this, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                forward(&sync_sub, &*own_sub, &*cb_sub, this, input, window, cx);
            }
        },
    );
    let sync_obs = sync.clone();
    let obs = cx.observe_in(input, window, move |this, input, window, cx| {
        forward(&sync_obs, &*ownership, &*on_value, this, &input, window, cx);
    });

    (sync, vec![sub, obs])
}

/// Checks `ownership` and either forwards a changed value to `on_value`,
/// applies an authoritative replacement to `input`, or drops a stale
/// notification.
fn forward<V: 'static>(
    sync: &ValueSync,
    ownership: &impl Fn(&mut V, &mut Context<V>) -> Ownership,
    on_value: &impl Fn(&mut V, String, &mut Window, &mut Context<V>),
    this: &mut V,
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    match ownership(this, cx) {
        Ownership::Current => {
            let value = input.read(cx).value().to_string();

            if *sync.last.borrow() != value {
                *sync.last.borrow_mut() = value.clone();
                on_value(this, value, window, cx);
            }
        }
        Ownership::Replace(text) => {
            sync.set_value(input, text, window, cx);
        }
        Ownership::Stale => {}
    }
}

/// Multi-line twin of [`observe_value`] for a kit [`TextareaState`].
///
/// Subscribes to [`InputEvent::Change`] and observes `textarea` so both
/// committed edits and marked IME composition text call `on_value` with the
/// textarea's full current string whenever it changes and `ownership` reports
/// [`Ownership::Current`]. Programmatic replacements through
/// [`ValueSync::set_textarea_value`] or [`Ownership::Replace`] are recorded and
/// never echoed back.
pub fn observe_textarea_value<V: 'static>(
    textarea: &Entity<TextareaState>,
    window: &mut Window,
    cx: &mut Context<V>,
    ownership: impl Fn(&mut V, &mut Context<V>) -> Ownership + 'static,
    on_value: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
) -> (ValueSync, Vec<Subscription>) {
    let last = Rc::new(RefCell::new(textarea.read(cx).value().to_string()));
    let sync = ValueSync {
        last: Rc::clone(&last),
    };
    let ownership = Rc::new(ownership);
    let on_value = Rc::new(on_value);
    let sync_sub = sync.clone();
    let own_sub = Rc::clone(&ownership);
    let cb_sub = Rc::clone(&on_value);
    let sub = cx.subscribe_in(
        textarea,
        window,
        move |this, textarea, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                forward_textarea(&sync_sub, &*own_sub, &*cb_sub, this, textarea, window, cx);
            }
        },
    );
    let sync_obs = sync.clone();
    let obs = cx.observe_in(textarea, window, move |this, textarea, window, cx| {
        forward_textarea(
            &sync_obs,
            &*ownership,
            &*on_value,
            this,
            &textarea,
            window,
            cx,
        );
    });

    (sync, vec![sub, obs])
}

/// Checks `ownership` for a [`TextareaState`] and either forwards a changed
/// value to `on_value`, applies an authoritative replacement to `textarea`, or
/// drops a stale notification.
fn forward_textarea<V: 'static>(
    sync: &ValueSync,
    ownership: &impl Fn(&mut V, &mut Context<V>) -> Ownership,
    on_value: &impl Fn(&mut V, String, &mut Window, &mut Context<V>),
    this: &mut V,
    textarea: &Entity<TextareaState>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    match ownership(this, cx) {
        Ownership::Current => {
            let value = textarea.read(cx).value().to_string();

            if *sync.last.borrow() != value {
                *sync.last.borrow_mut() = value.clone();
                on_value(this, value, window, cx);
            }
        }
        Ownership::Replace(text) => {
            sync.set_textarea_value(textarea, text, window, cx);
        }
        Ownership::Stale => {}
    }
}
