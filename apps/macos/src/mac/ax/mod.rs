//! The Accessibility API: other apps' windows and their element trees.

mod actions;
mod documents;
mod ffi;
mod focus;
mod guarded;
mod menu_path;
mod menus;
mod named;
mod placement;
#[cfg(test)]
mod tests;
mod text;
mod tree;
mod window;

pub(crate) use actions::{
    Action, action_result_if, actions, drag_slider, element_at, on_screen_at,
    open_in_address_field, perform, perform_if, target_at, try_action, try_action_if,
};
pub(crate) use actions::{CursorHint, CursorRegion, PointerHit, menu_opener_at, pointer_hit};
pub(crate) use documents::Documents;
pub(crate) use ffi::{
    MIN_READ_TIMEOUT, StringRead, app_flag, application, attribute, element_attribute,
    elements_attribute, ensure_web_tree, focused_app_pid, is_trusted, pid_of, same, set_attribute,
    set_attribute_if, set_attribute_result_if, set_enhanced_ui, set_global_timeout, settable,
    string_attribute, try_element_attribute, try_elements_attribute, try_string_attribute,
    try_string_attribute_until, try_string_attribute_with_timeout, window_id,
};
pub(crate) use focus::{
    enclosing_window_id, focused_secure_field, focused_window_id, is_secure_field,
    is_window_or_sheet_focused,
};
pub(crate) use focus::{host_window_id, read_focused_window_id, strict_focused_window_or_sheet_id};
pub(crate) use menu_path::{
    MenuLookupError, MenuPlace, menu_bar, menu_child, menu_frame, menu_item_enabled,
    menu_item_shown_at, menu_place, open_menus, submenu,
};
#[cfg(test)]
pub(crate) use menus::press_walk;
pub(crate) use menus::{Cancel, cancel_menu_until};
pub(crate) use menus::{
    MenuPress, NewWindow, cancel_menu_at, dock_app_at, menu_items, press_menu_item_at,
    press_new_window_with, press_reopen_item,
};
pub(crate) use named::{Named, Unfit};
#[cfg(test)]
pub(crate) use named::{chat_field, chat_field_here};
pub(crate) use placement::{
    MoveAllOutcome, MoveError, ReparkMoveError, element_return_size, lock_shield_error_message,
    move_all_into_if, move_element_into_if, move_into, move_into_if, move_selected_into_if,
    restore_frame, return_size, set_element_frame_if, set_frame, set_frame_asked_if,
    set_frame_holding_gate, set_frame_into_if, set_frame_repark_if, set_window_position,
};
pub(crate) use text::{
    MAIN_THREAD_LOOKUPS, editing, focused_text, is_focused_element, may_be_web_terminal,
    select_all, selected_range, set_selected_range_if, text_focus,
};
pub(crate) use text::{activation_focus, focus_webkit_field, needs_webkit_focus};
pub(crate) use tree::{
    Page, Snapshot, SnapshotError, in_web_area, left_page, page, page_digest, says, snapshot,
    web_actions, web_area, web_area_at, web_url,
};
#[cfg(test)]
pub(crate) use window::QuickWindow;
pub(crate) use window::{
    Belongs, QuickRole, QuickWindows, belongs, close, document_path, frame, has_sheet,
    host_window_element, host_window_target, in_title_strip, in_window, is_main, is_minimized,
    is_minimized_or_fullscreen, make_main, make_main_if, minimize, omits_window, on_title_bar,
    placed, set_minimized, set_minimized_if, set_position, set_size, sheets, show_app, show_app_if,
    title_bar_element, window_element, window_is_standard, window_of, window_or_sheet,
    windows_minimized, windows_minimized_for, windows_quick, windows_quick_status,
};

use objc2_application_services::AXUIElement;
use objc2_core_foundation::CFRetained;

pub(crate) type Element = CFRetained<AXUIElement>;

/// An element that can move to another thread: the AX API may be called
/// from any thread, and its calls block on the target app, so they belong
/// off the main thread.
pub(crate) struct Sendable(pub Element);
// SAFETY: an AX element is a thread-safe CF object, and the AX API may be called from any thread (see the type's doc); `Sendable` holds nothing else.
unsafe impl Send for Sendable {}

impl Sendable {
    /// The element. A method, so a closure captures the whole Sendable.
    pub(crate) fn get(&self) -> &Element {
        &self.0
    }

    pub(crate) fn perform(&self, action: &str) -> bool {
        perform(&self.0, action)
    }
}

pub(crate) use agent_screen_model::launch::{MenuEntry, file_url_path, pick_new_window};
