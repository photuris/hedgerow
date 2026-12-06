//! Paint priorities for deferred shell layers and the [`LayerStack`] focus
//! net that keeps keyboard focus inside the topmost open input layer or the
//! shell root.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{App, FocusHandle, Window};

/// Paint priority for the sidebar row context menu.
pub const PRIORITY_ROW_MENU: usize = 1;

/// Paint priority for the message bubble context menu.
pub const PRIORITY_MSG_MENU: usize = 1;

/// Paint priority for the import contact dialog.
pub const PRIORITY_IMPORT: usize = 2;

/// Paint priority for device or connection confirmations.
pub const PRIORITY_SETTINGS: usize = 2;

/// Paint priority for the remove contact confirmation.
pub const PRIORITY_REMOVE_CONTACT: usize = 3;

/// Paint priority for channel confirmations.
pub const PRIORITY_CHANNEL: usize = 3;

/// Paint priority for the contact export card dialog.
pub const PRIORITY_EXPORT: usize = 4;

/// Paint priority for the command palette overlay (top modal tier, below
/// [`PRIORITY_TOAST`]).
#[allow(
    dead_code,
    reason = "paint priority reserved for command palette layer"
)]
pub const PRIORITY_PALETTE: usize = 4;

/// Paint priority for the passive toast overlay (never pushed onto
/// [`LayerStack`]).
pub const PRIORITY_TOAST: usize = 5;

/// Tracks open input layers (menus, dialogs, confirmations) by paint priority
/// during each frame so the shell's focus net keeps focus inside the topmost
/// open layer, or returns focus to the shell root when none is open.
#[derive(Clone, Default)]
pub struct LayerStack {
    /// Active `(priority, focus_handle)` entries for open input layers.
    entries: Rc<RefCell<Vec<(usize, FocusHandle)>>>,
}

impl LayerStack {
    /// Clears all entries at the start of a shell render.
    pub fn clear(&self) {
        self.entries.borrow_mut().clear();
    }

    /// Registers an open input layer's focus handle at `priority`.
    pub fn push(&self, priority: usize, handle: FocusHandle) {
        let mut entries = self.entries.borrow_mut();

        if !entries
            .iter()
            .any(|(p, existing)| *p == priority && *existing == handle)
        {
            entries.push((priority, handle));
        }
    }

    /// Removes `handle` when a view closes its layer between shell renders.
    pub fn remove(&self, handle: &FocusHandle) {
        self.entries
            .borrow_mut()
            .retain(|(_, existing)| existing != handle);
    }

    /// Returns the focus handle of the highest-priority open layer, breaking
    /// ties in favor of the most recently pushed entry.
    pub fn top(&self) -> Option<FocusHandle> {
        let entries = self.entries.borrow();
        let mut best: Option<(usize, &FocusHandle)> = None;

        for (priority, handle) in entries.iter() {
            if best.is_none_or(|(best_priority, _)| *priority >= best_priority) {
                best = Some((*priority, handle));
            }
        }

        best.map(|(_, handle)| handle.clone())
    }

    /// Ensures focus stays inside the topmost open layer if any is open, else
    /// inside `root`.
    pub fn apply_net(&self, root: &FocusHandle, window: &mut Window, cx: &mut App) {
        if let Some(top) = self.top() {
            if !top.contains_focused(window, cx) {
                window.focus(&top, cx);
            }
        } else if !root.contains_focused(window, cx) {
            window.focus(root, cx);
        }
    }
}
