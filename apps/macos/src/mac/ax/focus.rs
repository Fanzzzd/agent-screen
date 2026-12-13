use super::ffi::{
    application, element_attribute, string_attribute, try_elements_attribute, try_string_attribute,
    window_id,
};
use super::window::host_window_element;
use super::{Element, try_element_attribute};
use crate::model::WindowTarget;
use objc2_application_services::{AXError, AXUIElement};

pub(crate) fn enclosing_window_id(element: &AXUIElement) -> Option<u32> {
    enclosing_window_id_with_timeout(element, 0.1)
}

/// Runs `reset` when dropped, so every return path of a function runs it.
pub(super) struct ResetOnDrop<F: FnMut()>(pub(super) F);

impl<F: FnMut()> Drop for ResetOnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

fn enclosing_window_id_with_timeout(element: &AXUIElement, timeout: f32) -> Option<u32> {
    // SAFETY: `element` is a live AX element, and setting its messaging timeout only stores the
    // value on it.
    unsafe { element.set_messaging_timeout(timeout) };
    // `element` may be one the caller stores (a numbered element): put its
    // timeout back to the system default (0.0) on every way out.
    let _reset = ResetOnDrop(|| {
        // SAFETY: `element` is a live AX element, and setting its messaging timeout only stores
        // the value on it.
        unsafe { element.set_messaging_timeout(0.0) };
    });
    if let Some(id) = window_id(element) {
        return Some(id);
    }
    let mut parent = element_attribute(element, "AXParent");
    for _ in 0..16 {
        let Some(p) = parent else { break };
        // SAFETY: `p` is a live AX element, and setting its messaging timeout only stores the
        // value on it.
        unsafe { p.set_messaging_timeout(timeout) };
        if let Some(id) = window_id(&p) {
            return Some(id);
        }
        parent = element_attribute(&p, "AXParent");
    }
    if let Some(w) = element_attribute(element, "AXWindow") {
        // SAFETY: `w` is a live AX element, and setting its messaging timeout only stores the
        // value on it.
        unsafe { w.set_messaging_timeout(timeout) };
        return window_id(&w);
    }
    None
}

/// Strict enclosing-window walk without `AXWindow` fallback: walks `AXParent`
/// up to 64 hops, stops immediately if it reaches an `AXSheet` whose window ID
/// is unreadable or any ancestor whose `AXRole` cannot be read (never climbing
/// past an unverified sheet into its host window), and returns `None` on any
/// AX error or unresolved chain.
pub(super) fn strict_enclosing_window_id_walk<T>(
    start: T,
    mut read_window_id: impl FnMut(&T) -> Option<u32>,
    mut read_role: impl FnMut(&T) -> Result<Option<String>, AXError>,
    mut read_parent: impl FnMut(&T) -> Result<Option<T>, AXError>,
) -> Option<u32> {
    let mut current = start;
    for _ in 0..=64 {
        if let Some(id) = read_window_id(&current) {
            return Some(id);
        }
        match read_role(&current) {
            Ok(Some(role)) if role != "AXSheet" => {}
            _ => return None,
        }
        match read_parent(&current) {
            Ok(Some(parent)) => current = parent,
            Ok(None) | Err(_) => return None,
        }
    }
    None
}

pub(super) fn strict_enclosing_window_id(element: &Element) -> Option<u32> {
    const TIMEOUT: f32 = 0.1;
    // SAFETY: `element` is a live AX element, and setting its messaging timeout only stores the
    // value on it.
    unsafe { element.set_messaging_timeout(TIMEOUT) };
    let _reset = ResetOnDrop(|| {
        // SAFETY: `element` is a live AX element, and setting its messaging timeout only stores
        // the value on it.
        unsafe { element.set_messaging_timeout(0.0) };
    });
    let mut is_root = true;
    strict_enclosing_window_id_walk(
        element.clone(),
        |el| {
            if !is_root {
                // SAFETY: `el` is a live AX element, and setting its messaging timeout only stores
                // the value on it.
                unsafe { el.set_messaging_timeout(TIMEOUT) };
            }
            is_root = false;
            window_id(el)
        },
        |el| try_string_attribute(el, "AXRole"),
        |el| try_element_attribute(el, "AXParent"),
    )
}

/// The window an app sends keys to: its focused window. Asked before input,
/// so a hung app gets 0.1 s, not the usual 1 s.
pub(crate) fn focused_window_id(pid: i32) -> Option<u32> {
    read_focused_window_id(pid).ok().flatten()
}

/// `focused_window_id`, telling an app that named no focused window
/// (`Ok(None)`) from a read that failed, as when it timed out (`Err`).
pub(crate) fn read_focused_window_id(pid: i32) -> Result<Option<u32>, AXError> {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(0.1) };
    Ok(try_element_attribute(&app, "AXFocusedWindow")?.and_then(|w| window_id(&w)))
}

/// Whether `element` is a password field, native or on a web page
/// (`direct_input::is_secure_field`).
pub(crate) fn is_secure_field(element: &AXUIElement) -> bool {
    agent_screen_model::direct_input::is_secure_field(
        string_attribute(element, "AXRole").as_deref(),
        string_attribute(element, "AXSubrole").as_deref(),
    )
}

/// Whether app `pid`'s focused element is a password field. Web password
/// fields in Chromium, Electron and Safari don't always turn on Secure
/// Input, so keyboard steps on a User Display read this too.
pub(crate) fn focused_secure_field(pid: i32) -> bool {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(0.1) };
    element_attribute(&app, "AXFocusedUIElement").is_some_and(|el| is_secure_field(&el))
}

/// What `AXFocusedUIElement` says about the currently focused window or sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusedElementOwner {
    /// Confirmed no `AXFocusedUIElement` (`NoValue` / `AttributeUnsupported`).
    Absent,
    /// Resolved via `AXParent` walk to window or sheet ID `id`.
    Window(u32),
    /// Focused element sits inside a sheet whose `CGWindowID` is unreadable, or
    /// the AX query failed: must not fall back to the host `AXFocusedWindow`,
    /// which would hide an active modal sheet.
    Unresolved,
}

/// Whether the focused window has a sheet attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttachedSheet {
    /// No sheet is attached, or the app does not report sheets.
    None,
    /// A sheet is attached; `None` when its `CGWindowID` is unreadable or the
    /// query failed.
    Sheet(Option<u32>),
}

pub(super) fn resolve_focused_window_or_sheet(
    element_owner: FocusedElementOwner,
    focused_window_id: Option<u32>,
    focused_window_sheet: AttachedSheet,
) -> Option<u32> {
    match element_owner {
        FocusedElementOwner::Window(id) => Some(id),
        FocusedElementOwner::Unresolved => None,
        FocusedElementOwner::Absent => match focused_window_sheet {
            // If the focused window has an attached sheet, return the sheet's
            // own ID (or None if unreadable) instead of hiding it behind the host.
            AttachedSheet::Sheet(sheet_id) => sheet_id,
            AttachedSheet::None => focused_window_id,
        },
    }
}

pub(super) fn strict_owner_walk<T>(
    start: T,
    mut read_window_id: impl FnMut(&T) -> Option<u32>,
    mut read_role: impl FnMut(&T) -> Result<Option<String>, AXError>,
    mut read_parent: impl FnMut(&T) -> Result<Option<T>, AXError>,
) -> Option<u32> {
    let mut current = start;
    for _ in 0..=64 {
        if let Some(id) = read_window_id(&current) {
            return Some(id);
        }
        // Only climb past elements whose role is affirmatively read and not
        // `AXSheet`. If `AXRole` fails or is absent, we cannot tell whether
        // this node is a sheet, so stop instead of climbing to the host window.
        match read_role(&current) {
            Ok(Some(role)) if role != "AXSheet" => {}
            _ => return None,
        }
        match read_parent(&current) {
            Ok(Some(parent)) => current = parent,
            Ok(None) | Err(_) => return None,
        }
    }
    None
}

fn focused_element_owner(app: &AXUIElement) -> FocusedElementOwner {
    match try_element_attribute(app, "AXFocusedUIElement") {
        Ok(None) => FocusedElementOwner::Absent,
        Err(_) => FocusedElementOwner::Unresolved,
        Ok(Some(el)) => {
            let mut is_first = true;
            match strict_owner_walk(
                el,
                |cur| {
                    if !is_first {
                        // SAFETY: `cur` is a live AX element, and setting its messaging timeout
                        // only stores the value on it.
                        unsafe { cur.set_messaging_timeout(0.1) };
                    }
                    is_first = false;
                    window_id(cur)
                },
                |cur| try_string_attribute(cur, "AXRole"),
                |cur| try_element_attribute(cur, "AXParent"),
            ) {
                Some(id) => FocusedElementOwner::Window(id),
                None => FocusedElementOwner::Unresolved,
            }
        }
    }
}

/// The ID of `pid`'s focused window or modal sheet for `FocusGuard`. Inspects
/// `AXFocusedUIElement` BEFORE `AXFocusedWindow` (strict owner lookup) so a
/// sheet taking keyboard input over a host window is never hidden behind the
/// host's window ID.
pub(crate) fn strict_focused_window_or_sheet_id(pid: i32) -> Option<u32> {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(0.1) };
    let element_owner = focused_element_owner(&app);
    if !matches!(element_owner, FocusedElementOwner::Absent) {
        return resolve_focused_window_or_sheet(element_owner, None, AttachedSheet::None);
    }
    let window = element_attribute(&app, "AXFocusedWindow")?;
    // SAFETY: `window` is a live AX element, and setting its messaging timeout only stores the
    // value on it.
    unsafe { window.set_messaging_timeout(0.1) };
    let sheet = match try_elements_attribute(&window, "AXSheets") {
        Ok(sheets) if !sheets.is_empty() => {
            let sheet_id = sheets.iter().find_map(|s| {
                // SAFETY: `s` is a live AX element, and setting its messaging timeout only stores
                // the value on it.
                unsafe { s.set_messaging_timeout(0.1) };
                window_id(s)
            });
            AttachedSheet::Sheet(sheet_id)
        }
        Ok(_) | Err(AXError::AttributeUnsupported) => AttachedSheet::None,
        Err(_) => AttachedSheet::Sheet(None),
    };
    let focused_id = enclosing_window_id_with_timeout(&window, 0.1);
    resolve_focused_window_or_sheet(FocusedElementOwner::Absent, focused_id, sheet)
}

fn focused_window_or_sheet_id(pid: i32) -> Option<u32> {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(0.1) };
    if let Some(window) = element_attribute(&app, "AXFocusedWindow")
        .and_then(|w| enclosing_window_id_with_timeout(&w, 0.1))
    {
        return Some(window);
    }
    element_attribute(&app, "AXFocusedUIElement")
        .and_then(|el| enclosing_window_id_with_timeout(&el, 0.1))
}

/// The enclosing host `AXWindow` ID when `target` is a modal sheet, or
/// `target.window_id` itself when `target` is a normal window.
pub(crate) fn host_window_id(target: WindowTarget) -> Option<u32> {
    host_window_element(target).and_then(|w| window_id(&w))
}

fn main_window_id(pid: i32) -> Option<u32> {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(0.1) };
    let window = element_attribute(&app, "AXMainWindow")?;
    enclosing_window_id_with_timeout(&window, 0.1)
}

/// Whether `target` (or the parent `AXWindow` hosting `target` when `target`
/// is a sheet) is currently `target.pid`'s focused window (#205). When an
/// inactive AppKit app has a modal sheet open, `AXFocusedWindow` can be empty
/// while `AXFocusedUIElement` sits inside the sheet or `AXMainWindow` names
/// the sheet's host window.
pub(crate) fn is_window_or_sheet_focused(target: WindowTarget) -> bool {
    let host_id = host_window_element(target).and_then(|w| window_id(&w));
    if let Some(focused) = focused_window_or_sheet_id(target.pid) {
        return focused == target.window_id || host_id == Some(focused);
    }
    host_id.is_some_and(|id| id != target.window_id && main_window_id(target.pid) == Some(id))
}
