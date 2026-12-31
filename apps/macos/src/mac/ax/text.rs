use super::ffi::{
    application, attribute, element_attribute, elements_attribute, focused_app_pid, publish_once,
    same, set_attribute_if, set_computed_attribute_if, settable, string_attribute, try_attribute,
    web_tree_pending, web_tree_ready, window_id,
};
use super::focus::strict_enclosing_window_id;
use super::tree::in_web_area;
use super::window::{ax_value, frame, window_element};
use super::{Element, try_element_attribute, window_or_sheet};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::tree::{MAX_DEPTH, MAX_VISITS};
use agent_screen_model::viewer_keys::{Element as FocusedElement, Focus, caret_in, focus_of};
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType};
use std::ffi::c_void;
use std::ptr::NonNull;

/// Lookups of the text focus made on the main thread, which none should be.
pub(crate) static MAIN_THREAD_LOOKUPS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// What has the keyboard in `target`'s app, for editable text its caret in
/// global top-left points (`viewer_keys::caret_in`), and a hash of the
/// focused element. Other when the app reports no focused element, or one
/// in another window that is no password field. Unanswered, so keys don't
/// compose, when a call fails or times out, or when a Chromium or Electron
/// app, asked to publish its page here the first time, hasn't yet: until
/// then it reports no element, or the page itself, for a focused password
/// field.
///
/// Each call waits at most 100 ms for the app. Never on the main thread,
/// where keys are handled: `MAIN_THREAD_LOOKUPS` counts any that is, for
/// tests.
/// What has the keyboard in `target`, its caret, the focused element as a
/// hash, and the element's frame.
pub(crate) fn text_focus(target: WindowTarget) -> (Focus, Option<Rect>, Option<u64>, Option<Rect>) {
    use std::hash::{Hash, Hasher};
    // SAFETY: `pthread_main_np` takes no arguments and only reads whether the calling thread is the main one.
    if unsafe { libc::pthread_main_np() } == 1 {
        MAIN_THREAD_LOOKUPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let web = publish_once(target.pid);
    let pending = || web && web_tree_pending(target.pid);
    // SAFETY: `AXUIElementCreateApplication` accepts any pid and returns an owned element without messaging the app.
    let app = unsafe { AXUIElement::new_application(target.pid) };
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { app.set_messaging_timeout(0.1) };
    let element = match try_attribute(&app, "AXFocusedUIElement") {
        Ok(Some(value)) => value.downcast::<AXUIElement>().ok(),
        Ok(None) => None,
        Err(error) => {
            tracing::debug!("ax: {} gave no focused element: {error:?}", target.pid);
            return (Focus::Unanswered, None, None, None);
        }
    };
    let Some(element) = element else {
        tracing::debug!("ax: {} reports no focused element", target.pid);
        let focus = if pending() {
            Focus::Unanswered
        } else {
            Focus::Other
        };
        return (focus, None, None, None);
    };
    let id = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        element.hash(&mut hasher);
        Some(hasher.finish())
    };
    // SAFETY: `element` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { element.set_messaging_timeout(0.1) };
    let (Ok(role), Ok(subrole)) = (
        try_attribute(&element, "AXRole"),
        try_attribute(&element, "AXSubrole"),
    ) else {
        tracing::debug!("ax: {} gave no role for its focused element", target.pid);
        return (Focus::Unanswered, None, None, None);
    };
    let text = |v: Option<CFRetained<CFType>>| {
        v.and_then(|v| v.downcast_ref::<CFString>().map(ToString::to_string))
    };
    let (role, subrole) = (text(role), text(subrole));
    let editable = attribute(&element, "AXEditable")
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
        .unwrap_or(false);
    let range = attribute(&element, "AXSelectedTextRange").and_then(|v| range_value(&v));
    let focus = focus_of(FocusedElement {
        role: role.as_deref(),
        subrole: subrole.as_deref(),
        editable,
        value_settable: settable(&element, "AXValue"),
        selection: range.is_some(),
    });
    let element_frame = frame(&element);
    let window = element_attribute(&element, "AXWindow").and_then(|w| window_id(&w));
    if window != Some(target.window_id) {
        tracing::debug!(
            "ax: the focused element of {} is {focus:?} in window {window:?}",
            target.pid
        );
        // A password field in a sheet or panel still is one.
        let focus = match focus {
            Focus::Secure => Focus::Secure,
            _ if pending() => Focus::Unanswered,
            _ => Focus::Other,
        };
        return (focus, None, id, element_frame);
    }
    // A field in the page shows its tree is up; the address bar doesn't.
    if matches!(focus, Focus::Text | Focus::Secure)
        && pending()
        && in_web_area(&element) == Some(true)
    {
        web_tree_ready(target.pid);
    }
    if focus != Focus::Text {
        tracing::debug!(
            "ax: the focused element of {} is {role:?} {subrole:?}",
            target.pid
        );
        let focus = if focus == Focus::Other && pending() {
            Focus::Unanswered
        } else {
            focus
        };
        return (focus, None, id, element_frame);
    }
    let caret = range.zip(element_frame).and_then(|(range, frame)| {
        let (location, length) = (to_usize(range.location), to_usize(range.length));
        let before = (length == 0 && location > 0)
            .then(|| bounds_for_range(&element, location - 1, 1))
            .flatten();
        let selection = bounds_for_range(&element, location, length);
        caret_in(frame, location, length, before, selection)
    });
    (focus, caret, id, element_frame)
}

// Electron and browsers can expose identical roles for different internal
// widgets, and can omit marked ranges. AX cannot distinguish those cases.
pub(crate) fn activation_focus(
    pid: i32,
) -> Result<Option<agent_screen_model::activation_hold::Role>, AXError> {
    use super::ffi::{application, try_attribute, try_element_attribute, try_string_attribute};
    let app = application(pid);
    // SAFETY: these live AX objects belong to this bounded query.
    unsafe { app.set_messaging_timeout(0.1) };
    let Some(element) = try_element_attribute(&app, "AXFocusedUIElement")? else {
        return Ok(None);
    };
    // SAFETY: the element stays retained for this query.
    unsafe { element.set_messaging_timeout(0.1) };
    if let Some(value) = try_attribute(&element, "AXMarkedTextRange")?
        && range_value(&value).is_none_or(|range| range.length != 0)
    {
        return Err(AXError::Failure);
    }
    let role = try_string_attribute(&element, "AXRole")?;
    let subrole = try_string_attribute(&element, "AXSubrole")?;
    Ok(role.map(|role| (role, subrole)))
}

fn range_value(value: &CFType) -> Option<objc2_core_foundation::CFRange> {
    let value = value.downcast_ref::<AXValue>()?;
    let mut range = objc2_core_foundation::CFRange::new(0, 0);
    // SAFETY: the AXValue holds a `CFRange`, and the out-pointer is a live local of the matching struct, so the call writes only that many bytes.
    unsafe {
        value.value(
            AXValueType::CFRange,
            NonNull::from(&mut range).cast::<c_void>(),
        )
    }
    .then_some(range)
}

fn to_usize(n: isize) -> usize {
    usize::try_from(n).unwrap_or(0)
}

fn to_isize(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

fn bounds_for_range(element: &AXUIElement, location: usize, length: usize) -> Option<Rect> {
    let range = objc2_core_foundation::CFRange::new(to_isize(location), to_isize(length));
    let parameter = ax_value(AXValueType::CFRange, &range)?;
    let name = CFString::from_static_str("AXBoundsForRange");
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` and `parameter` are live CF objects, and `value` is a live local out-pointer
    // that starts null; AX writes an owned CFType into it on success.
    let error = unsafe {
        element.copy_parameterized_attribute_value(&name, &parameter, NonNull::from(&mut value))
    };
    if error != AXError::Success || value.is_null() {
        return None;
    }
    // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there, which the `CFRetained` now releases.
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) };
    let value = value.downcast_ref::<AXValue>()?;
    let mut rect = objc2_core_foundation::CGRect::default();
    // SAFETY: the AXValue holds a `CGRect`, and the out-pointer is a live local of the matching struct, so the call writes only that many bytes.
    unsafe {
        value.value(
            AXValueType::CGRect,
            NonNull::from(&mut rect).cast::<c_void>(),
        )
    }
    .then_some(())?;
    (rect.size.height > 0.0).then(|| {
        Rect::new(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        )
    })
}

pub(crate) fn selected_range(element: &AXUIElement) -> Option<(usize, usize)> {
    let range = attribute(element, "AXSelectedTextRange").and_then(|v| range_value(&v))?;
    let start = usize::try_from(range.location).ok()?;
    let length = usize::try_from(range.length).ok()?;
    Some((start, length))
}

/// Take the process's App Turn, re-check `allowed`, and update
/// `AXSelectedTextRange` only if `allowed` still returns `true`.
pub(crate) fn set_selected_range_if(
    element: &AXUIElement,
    (start, length): (usize, usize),
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    let range = objc2_core_foundation::CFRange::new(to_isize(start), to_isize(length));
    let value = ax_value(AXValueType::CFRange, &range)?;
    set_attribute_if(element, "AXSelectedTextRange", &value, allowed)
}

/// Whether the element focused in `target` takes text: a field, a text
/// area, a combo or search box, or anything with a settable value and a
/// caret. An app in the background may name no focused element, as
/// Chromium doesn't once it was in front and went back: then the window's
/// own elements say which one has focus.
pub(crate) fn editing(target: WindowTarget) -> bool {
    let takes_text = |e: &AXUIElement| {
        matches!(
            string_attribute(e, "AXRole").as_deref(),
            Some("AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
        ) || (settable(e, "AXValue") && attribute(e, "AXSelectedTextRange").is_some())
    };
    if let Some(focused) = element_attribute(&application(target.pid), "AXFocusedUIElement") {
        return takes_text(&focused);
    }
    let Some(window) = window_element(target) else {
        return false;
    };
    let mut stack = vec![(window, 0)];
    let mut visits = 0;
    while let Some((element, depth)) = stack.pop() {
        visits += 1;
        if visits > MAX_VISITS {
            return false;
        }
        if depth > 0 && is_focused(&element) {
            return takes_text(&element);
        }
        if depth < MAX_DEPTH {
            stack.extend(
                elements_attribute(&element, "AXChildren")
                    .into_iter()
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    false
}

/// Whether `element` is its app's focused element, the one its keys go to.
pub(crate) fn is_focused_element(pid: i32, element: &AXUIElement) -> bool {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { app.set_messaging_timeout(0.2) };
    element_attribute(&app, "AXFocusedUIElement").is_some_and(|f| same(&f, element))
}

/// The text field that has focus in `target`, when the app says what it
/// holds: a password field doesn't.
pub(crate) fn focused_text(target: WindowTarget) -> Option<Element> {
    element_attribute(&application(target.pid), "AXFocusedUIElement")
        .filter(|e| {
            matches!(
                string_attribute(e, "AXRole").as_deref(),
                Some("AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
            )
        })
        .filter(|e| string_attribute(e, "AXValue").is_some())
        .filter(|e| {
            element_attribute(e, "AXWindow")
                .and_then(|w| window_id(&w))
                .is_some_and(|id| id == target.window_id)
        })
}

/// Whether `field` may be where xterm.js, the terminal of VS Code and
/// other web apps, takes keys: it is, or the app didn't say its classes.
/// It can send Option with a key as Escape and the key.
pub(crate) fn may_be_web_terminal(field: &AXUIElement) -> bool {
    let Some(classes) = attribute(field, "AXDOMClassList") else {
        return true;
    };
    let Some(classes) = classes.downcast_ref::<CFArray>() else {
        return true;
    };
    // SAFETY: `CFArray<T>` is a typed view of the same object for every `T`, and AX arrays hold CF objects.
    let classes = unsafe { &*std::ptr::from_ref(classes).cast::<CFArray<CFType>>() };
    classes.iter().any(|class| {
        class
            .downcast_ref::<CFString>()
            .is_some_and(|class| class.to_string() == "xterm-helper-textarea")
    })
}

/// What `AXFocusedUIElement` tells `select_all` about the target window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusedState {
    /// No `AXFocusedUIElement` exists in the app.
    None,
    /// Focused element is confirmed in another window while this app is in
    /// the background.
    OtherBackgroundWindow,
    /// Focused element is in another window while this app is frontmost
    /// (the user's window): never write `AXFocused` on `first_text`.
    OtherFrontWindow,
    /// Focused element exists, and its owning window could not be read:
    /// leave focus alone rather than moving it to `first_text`.
    OwnerUnknown,
    /// Focused element is in `target.window_id` (directly or via its
    /// enclosing sheet), and whether it holds a string `AXValue`.
    InTarget { has_text: bool },
}

/// Where `select_all` looks for the text to select.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SelectAllTarget {
    /// The focused element of the window, which holds text.
    Focused,
    /// Leave focus where it is and let the caller post cmd+a (or run its
    /// reachability check).
    Key,
    /// Nothing in the window has focus: take its first text field.
    FirstText,
}

pub(super) fn select_all_target(state: FocusedState) -> SelectAllTarget {
    match state {
        FocusedState::InTarget { has_text: true } => SelectAllTarget::Focused,
        FocusedState::InTarget { has_text: false }
        | FocusedState::OwnerUnknown
        | FocusedState::OtherFrontWindow => SelectAllTarget::Key,
        FocusedState::None | FocusedState::OtherBackgroundWindow => SelectAllTarget::FirstText,
    }
}

pub(super) fn classify_select_all_focus(
    focused_lookup: Result<bool, ()>,
    owner_window_id: Option<u32>,
    target_window_id: u32,
    app_is_frontmost: bool,
    has_text: bool,
) -> FocusedState {
    match focused_lookup {
        Err(()) => return FocusedState::OwnerUnknown,
        Ok(false) => {
            return if app_is_frontmost {
                FocusedState::OtherFrontWindow
            } else {
                FocusedState::None
            };
        }
        Ok(true) => {}
    }
    match owner_window_id {
        Some(id) if id == target_window_id => FocusedState::InTarget { has_text },
        Some(_) if app_is_frontmost => FocusedState::OtherFrontWindow,
        Some(_) => FocusedState::OtherBackgroundWindow,
        None => FocusedState::OwnerUnknown,
    }
}

/// Whether `pid` currently owns frontmost activation or global keyboard focus,
/// queried live (not from cached `NSWorkspace` activation notifications).
/// Queries AX global focus FIRST (failing closed if AX returns `None`), then
/// checks fast `NSWorkspace` `frontmost_pid()` AFTER the AX query so an
/// activation occurring during the AX query is never missed.
fn is_app_active(pid: i32) -> bool {
    focused_app_pid().is_none_or(|p| p == pid) || crate::mac::app::frontmost_pid() == Some(pid)
}

fn same_optional_element(a: Option<&Element>, b: Option<&Element>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => **x == **y,
        _ => false,
    }
}

fn select_all_focus_state(target: WindowTarget) -> (Option<Element>, Option<String>, FocusedState) {
    // Sample app activation BOTH before and after the blocking AX lookup so
    // an app coming forward during `AXFocusedUIElement` or parent traversal
    // never slips through as a background app eligible for `FirstText`.
    let front_before = is_app_active(target.pid);
    // Distinguish genuine absence of a focused element from AX read failure,
    // and resolve window ownership strictly via `AXParent` (no `AXWindow`
    // fallback, which would misattribute a sheet's element to its host).
    match try_element_attribute(&application(target.pid), "AXFocusedUIElement") {
        Err(_) => {
            let is_front = front_before || is_app_active(target.pid);
            (
                None,
                None,
                classify_select_all_focus(Err(()), None, target.window_id, is_front, false),
            )
        }
        Ok(None) => {
            let is_front = front_before || is_app_active(target.pid);
            // Re-check `AXFocusedUIElement` AFTER `is_app_active` so a list or
            // control that gained focus during the activation lookup cannot be
            // displaced by `FirstText`.
            let still_none = matches!(
                try_element_attribute(&application(target.pid), "AXFocusedUIElement"),
                Ok(None)
            );
            if !still_none {
                return (
                    None,
                    None,
                    classify_select_all_focus(Err(()), None, target.window_id, is_front, false),
                );
            }
            (
                None,
                None,
                classify_select_all_focus(Ok(false), None, target.window_id, is_front, false),
            )
        }
        Ok(Some(el)) => {
            let owner = strict_enclosing_window_id(&el);
            let live_text = if owner == Some(target.window_id) {
                string_attribute(&el, "AXValue")
            } else {
                None
            };
            let has_text = live_text.is_some();
            // When the focused element is already in `target`, `classify_select_all_focus`
            // ignores `app_is_frontmost` — skip the extra blocking `is_app_active`
            // IPC so `still_same` runs immediately after reading `AXValue`.
            let is_front = if owner == Some(target.window_id) {
                front_before
            } else {
                front_before || is_app_active(target.pid)
            };
            // Re-read `AXFocusedUIElement` AFTER the blocking owner/value reads
            // so a same-app focus change (e.g. text field -> list) during those
            // reads cannot pass as the old field.
            let still_same = try_element_attribute(&application(target.pid), "AXFocusedUIElement")
                .ok()
                .flatten()
                .is_some_and(|now| *now == *el);
            if !still_same {
                return (
                    None,
                    None,
                    classify_select_all_focus(Err(()), None, target.window_id, is_front, false),
                );
            }
            let state =
                classify_select_all_focus(Ok(true), owner, target.window_id, is_front, has_text);
            (Some(el), live_text, state)
        }
    }
}

fn is_focused(element: &AXUIElement) -> bool {
    attribute(element, "AXFocused")
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
        .unwrap_or(false)
}

/// Focuses a text field in a `WebKit` page before its text is written:
/// `WebKit` answers a write to a field without focus with success and drops
/// it. Chromium takes the write either way, so its fields keep their focus.
/// False when `allowed` held the focus back: the write would be lost.
pub(crate) fn focus_webkit_field(field: &AXUIElement, allowed: impl FnOnce() -> bool) -> bool {
    if !needs_webkit_focus(field) {
        return true;
    }
    let mut let_out = false;
    set_attribute_if(field, "AXFocused", CFBoolean::new(true), || {
        let_out = allowed();
        let_out
    });
    let_out
}

/// Whether a write to `field` first has to give it focus.
pub(crate) fn needs_webkit_focus(field: &AXUIElement) -> bool {
    let has = |name| matches!(try_attribute(field, name), Ok(Some(_)));
    has("AXDOMIdentifier") && !has("ChromeAXNodeId") && !is_focused(field)
}

/// selects anything there.
pub(crate) fn select_all(target: WindowTarget, stopped: impl Fn() -> bool) -> bool {
    if stopped() {
        return false;
    }
    let (initial_focused_el, _initial_text, state) = select_all_focus_state(target);
    if stopped() {
        return false;
    }
    let mut from_first_text = false;
    let focused = match select_all_target(state) {
        SelectAllTarget::Focused => initial_focused_el.clone(),
        // A non-text element has focus, ownership is unreadable, or another
        // window of a frontmost app holds focus: leave focus untouched.
        SelectAllTarget::Key => return false,
        // A background app with no focused element in this window: take the
        // window's first text field and focus it ONLY if Takeover has not
        // started, the app is still in the background, and focus has not moved
        // to another element (including in another background window) during
        // the tree walk or App Turn wait. Require `Some(true)` so a refused
        // focus write never suppresses the native Cmd+A chord.
        SelectAllTarget::FirstText => {
            from_first_text = true;
            let window = window_or_sheet(target);
            window.and_then(|window| {
                if stopped() {
                    return None;
                }
                let field = first_text(&window, 0, &mut 0)?;
                set_attribute_if(&field, "AXFocused", CFBoolean::new(true), || {
                    if stopped() {
                        return false;
                    }
                    let (now_focused, _, now_state) = select_all_focus_state(target);
                    !stopped()
                        && matches!(select_all_target(now_state), SelectAllTarget::FirstText)
                        && same_optional_element(initial_focused_el.as_ref(), now_focused.as_ref())
                })
                .filter(|&ok| ok)?;
                Some(field)
            })
        }
    };
    let Some(focused) = focused else {
        return false;
    };
    if stopped() {
        return false;
    }
    let Some(text) = string_attribute(&focused, "AXValue") else {
        return false;
    };
    if !wait_for_text_to_settle(&focused, text, &stopped) {
        return false;
    }
    if stopped() || !settable(&focused, "AXSelectedTextRange") {
        return false;
    }
    // Acquire App Turn FIRST, then verify live focus and obtain the matching
    // live `AXValue` in one `select_all_focus_state` pass (for focused fields,
    // using the exact string read right before its `AXFocusedUIElement`
    // re-check so neither stale text nor post-read focus changes slip through).
    // For the background `FirstText` fallback, require `now_focused` to still
    // match the initial background focus element both before and after reading
    // `AXValue`.
    set_computed_attribute_if(&focused, "AXSelectedTextRange", || {
        if stopped() {
            return None;
        }
        let (now_focused, now_value, now_state) = select_all_focus_state(target);
        if stopped() {
            return None;
        }
        let live_text = match select_all_target(now_state) {
            SelectAllTarget::Focused => {
                if !now_focused.as_ref().is_some_and(|el| **el == *focused) {
                    return None;
                }
                now_value?
            }
            SelectAllTarget::FirstText => {
                if !from_first_text
                    || !same_optional_element(initial_focused_el.as_ref(), now_focused.as_ref())
                {
                    return None;
                }
                let text = string_attribute(&focused, "AXValue")?;
                if stopped() {
                    return None;
                }
                let (after_focused, after_value, after_state) = select_all_focus_state(target);
                if stopped() {
                    return None;
                }
                match select_all_target(after_state) {
                    SelectAllTarget::Focused
                        if after_focused.as_ref().is_some_and(|el| **el == *focused) =>
                    {
                        after_value?
                    }
                    SelectAllTarget::FirstText
                        if same_optional_element(
                            initial_focused_el.as_ref(),
                            after_focused.as_ref(),
                        ) =>
                    {
                        text
                    }
                    _ => return None,
                }
            }
            SelectAllTarget::Key => return None,
        };
        let range =
            objc2_core_foundation::CFRange::new(0, to_isize(live_text.encode_utf16().count()));
        // SAFETY: the pointer is a live reference to a `CFRange`, the struct that type describes, and `AXValueCreate` copies it.
        unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&range).cast::<c_void>()) }
    })
    .unwrap_or(false)
}

/// Typing just before can still be landing, and text checking such as
/// `TextEdit`'s automatic capitals rewrites a word late and moves the caret:
/// wait until `AXValue` holds still for 100 ms, at most 600 ms.
fn wait_for_text_to_settle(
    focused: &AXUIElement,
    mut text: String,
    stopped: &dyn Fn() -> bool,
) -> bool {
    let mut still = 0;
    for _ in 0..12 {
        if stopped() {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        if stopped() {
            return false;
        }
        let Some(now) = string_attribute(focused, "AXValue") else {
            still = 0;
            continue;
        };
        if now == text {
            still += 1;
            if still >= 2 {
                break;
            }
        } else {
            still = 0;
            text = now;
        }
    }
    true
}

/// The first text area or field under `element`, depth first.
fn first_text(element: &AXUIElement, depth: usize, visited: &mut usize) -> Option<Element> {
    *visited += 1;
    if depth > 12 || *visited > 400 {
        return None;
    }
    for child in elements_attribute(element, "AXChildren") {
        let role = string_attribute(&child, "AXRole").unwrap_or_default();
        if matches!(role.as_str(), "AXTextArea" | "AXTextField") {
            return Some(child);
        }
        if let Some(found) = first_text(&child, depth + 1, visited) {
            return Some(found);
        }
    }
    None
}
