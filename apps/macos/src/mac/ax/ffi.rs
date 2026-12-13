use super::Element;
use super::actions::Action;
use super::guarded::{Outcome, guarded, write_attribute};
use super::menus::MENU_NAMES;
use super::tree::web_area;
use super::window::window_element;
use crate::model::WindowTarget;
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType};
use std::ptr::NonNull;

unsafe extern "C" {
    /// _`AXUIElementGetWindow`, through the shim: the `CGWindowID` behind an AX window.
    fn SSAXWindowID(element: &AXUIElement, out: *mut u32) -> bool;
}

/// A screen coordinate as the `f32` the AX hit-test calls take.
#[expect(
    clippy::cast_possible_truncation,
    reason = "AX hit-tests take f32 and screen coordinates are far inside its range"
)]
pub(crate) fn coord(value: f64) -> f32 {
    value as f32
}

pub(crate) fn is_trusted() -> bool {
    // SAFETY: `AXIsProcessTrusted` takes no arguments and only reads this process's accessibility
    // grant.
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

/// Wait at most 1 s for any app to answer, not the default 6 s. Set on
/// the system-wide element, the timeout applies to every element.
pub(crate) fn set_global_timeout() {
    // SAFETY: `AXUIElementCreateSystemWide` returns an owned element, and setting its messaging
    // timeout only stores the value on it.
    unsafe { AXUIElement::new_system_wide().set_messaging_timeout(1.0) };
}

/// The pid of the app with keyboard focus, which may not be the frontmost
/// one: a launcher panel such as Spotlight's takes keys from behind it.
pub(crate) fn focused_app_pid() -> Option<i32> {
    // SAFETY: `AXUIElementCreateSystemWide` takes no arguments and returns an owned element.
    let system = unsafe { AXUIElement::new_system_wide() };
    let app = element_attribute(&system, "AXFocusedApplication")?;
    let mut pid = 0;
    // SAFETY: `pid` is a live local, so the out-pointer is valid; AX writes it only on success.
    let ok = unsafe { app.pid(NonNull::from(&mut pid)) } == AXError::Success;
    ok.then_some(pid)
}

/// An app's root element. A busy or modal app would otherwise hold each call
/// for 6 s.
pub(crate) fn application(pid: i32) -> Element {
    // SAFETY: `AXUIElementCreateApplication` accepts any pid and returns an owned element without
    // messaging the app.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(1.0) };
    app
}

pub(crate) fn attribute(element: &AXUIElement, name: &str) -> Option<CFRetained<CFType>> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` is a live CFString and `value` a live local out-pointer that starts null; AX
    // writes an owned CFType into it on success.
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if error != AXError::Success || value.is_null() {
        return None;
    }
    // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there, which
    // the `CFRetained` now releases.
    Some(unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) })
}

pub(crate) fn element_attribute(element: &AXUIElement, name: &str) -> Option<Element> {
    attribute(element, name)?.downcast::<AXUIElement>().ok()
}

/// Read an element attribute, distinguishing genuine absence (`Ok(None)` for
/// `AXError::NoValue` / `AXError::AttributeUnsupported`) from AX read errors
/// such as timeouts or `CannotComplete` (`Err(error)`).
pub(crate) fn try_element_attribute(
    element: &AXUIElement,
    name: &str,
) -> Result<Option<Element>, AXError> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` is a live CFString and `value` a live local out-pointer that starts null; AX
    // writes an owned CFType into it on success.
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if matches!(error, AXError::NoValue | AXError::AttributeUnsupported)
        || (error == AXError::Success && value.is_null())
    {
        return Ok(None);
    }
    if error != AXError::Success {
        return Err(error);
    }
    // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there, which
    // the `CFRetained` now releases.
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) };
    value
        .downcast::<AXUIElement>()
        .map(Some)
        .map_err(|_| AXError::Failure)
}

pub(crate) fn elements_attribute(element: &AXUIElement, name: &str) -> Vec<Element> {
    attribute(element, name)
        .map(|v| elements(&v))
        .unwrap_or_default()
}

/// The elements, or the error when the app gave no answer, as a busy one
/// doesn't within the messaging timeout. An attribute without a value is
/// an empty list.
pub(crate) fn try_elements_attribute(
    element: &AXUIElement,
    name: &str,
) -> Result<Vec<Element>, AXError> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` is a live CFString and `value` a live local out-pointer that starts null; AX
    // writes an owned CFType into it on success.
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if error == AXError::NoValue || error == AXError::Success && value.is_null() {
        return Ok(Vec::new());
    }
    if error != AXError::Success {
        return Err(error);
    }
    // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there, which
    // the `CFRetained` now releases.
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) };
    Ok(elements(&value))
}

pub(super) fn elements(value: &CFType) -> Vec<Element> {
    let Some(array) = value.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    let array: &CFArray<CFType> =
        // SAFETY: `CFArray<T>` is a typed view of the same object for every `T`, and AX array
        // attributes hold CFTypes; the view lives no longer than the array it borrows.
        unsafe { &*std::ptr::from_ref::<CFArray>(array).cast::<CFArray<CFType>>() };
    array
        .to_vec()
        .into_iter()
        .filter_map(|v| v.downcast::<AXUIElement>().ok())
        .collect()
}

pub(crate) fn string_attribute(element: &AXUIElement, name: &str) -> Option<String> {
    Some(
        attribute(element, name)?
            .downcast_ref::<CFString>()?
            .to_string(),
    )
}

pub(super) fn try_string_attribute(
    element: &AXUIElement,
    name: &str,
) -> Result<Option<String>, AXError> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` is a live CFString and `value` a live local out-pointer that starts null; AX
    // writes an owned CFType into it on success.
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if matches!(error, AXError::NoValue | AXError::AttributeUnsupported)
        || (error == AXError::Success && value.is_null())
    {
        return Ok(None);
    }
    if error != AXError::Success {
        return Err(error);
    }
    // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there, which
    // the `CFRetained` now releases.
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) };
    value
        .downcast_ref::<CFString>()
        .map(|s| Some(s.to_string()))
        .ok_or(AXError::Failure)
}

/// Outcome of reading a string Accessibility attribute with a bounded timeout.
/// Distinguishes a confirmed absence (`NoValue`) from a timeout, AX error, or
/// deadline cutoff (`Unavailable`) so a failed/timed-out first read can never
/// be mistaken for an unreadable element and turn an unverified write into
/// success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StringRead {
    Text(String),
    /// Confirmed no string value (`AXError::NoValue`, `AttributeUnsupported`,
    /// null, or non-string attribute).
    NoValue,
    /// Timeout, AX error (e.g. `CannotComplete`), or remaining budget below
    /// `MIN_READ_TIMEOUT`.
    Unavailable,
}

/// Shortest messaging timeout we ever pass to `AXUIElementSetMessagingTimeout`
/// (since `0.0` resets to the 1 s global default). Callers check remaining
/// budget against this floor and skip the read instead of rounding up past
/// their deadline.
pub(crate) const MIN_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(10);

/// Read a string attribute bounded by an absolute `deadline` without mutating
/// the messaging timeout on `element` (which may be shared across overlapping
/// calls via the numbered-element cache). Callers bound wall-clock latency
/// off-thread via `deadline` while the global 1 s AX timeout caps any hung IPC.
/// Returns `StringRead::Unavailable` immediately without calling Accessibility
/// when less than `MIN_READ_TIMEOUT` remains.
pub(crate) fn try_string_attribute_until(
    element: &AXUIElement,
    name: &str,
    deadline: std::time::Instant,
) -> StringRead {
    let name = CFString::from_str(name);
    let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
        return StringRead::Unavailable;
    };
    if remaining < MIN_READ_TIMEOUT {
        return StringRead::Unavailable;
    }
    if std::time::Instant::now() >= deadline {
        return StringRead::Unavailable;
    }
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` is a live CFString and `value` a live local out-pointer that starts null; AX
    // writes an owned CFType into it on success.
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if std::time::Instant::now() >= deadline {
        if error == AXError::Success && !value.is_null() {
            // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there,
            // which the `CFRetained` now releases.
            let _ = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) };
        }
        return StringRead::Unavailable;
    }
    if matches!(error, AXError::NoValue | AXError::AttributeUnsupported)
        || (error == AXError::Success && value.is_null())
    {
        return StringRead::NoValue;
    }
    if error != AXError::Success {
        return StringRead::Unavailable;
    }
    // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there, which
    // the `CFRetained` now releases.
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut())) };
    match value.downcast_ref::<CFString>() {
        Some(s) => StringRead::Text(s.to_string()),
        None => StringRead::NoValue,
    }
}

/// Whether the app lets clients change the attribute.
pub(crate) fn settable(element: &AXUIElement, name: &str) -> bool {
    let name = CFString::from_str(name);
    let mut settable: u8 = 0;
    // SAFETY: `name` is a live CFString and `settable` a live local byte that AX writes a Boolean
    // into.
    let error = unsafe { element.is_attribute_settable(&name, NonNull::from(&mut settable)) };
    error == AXError::Success && settable != 0
}

pub(crate) fn set_attribute(element: &AXUIElement, name: &str, value: &CFType) -> bool {
    write_attribute(element, name, value, || true) == Outcome::Done
}

/// Take the process's App Turn, re-check `allowed`, and set the attribute
/// only if `allowed` still returns `true`. Returns `None` when nothing was
/// sent: the turn was missed or `allowed` said no.
pub(crate) fn set_attribute_if(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    write_attribute(element, name, value, allowed).succeeded()
}

/// Take the process's App Turn, then compute the attribute value (or abort by
/// returning `None`) after App Turn admission so both the guard check and the
/// value itself reflect post-App-Turn state immediately before writing.
pub(super) fn set_computed_attribute_if<T: AsRef<CFType>>(
    element: &AXUIElement,
    name: &str,
    compute: impl FnOnce() -> Option<T>,
) -> Option<bool> {
    let name = CFString::from_str(name);
    guarded(element, || {
        let value = compute()?;
        // SAFETY: `name` and `value` are live CF objects and the element is live; a busy or gone
        // app only makes the request return an error.
        Some(unsafe { element.set_attribute_value(&name, value.as_ref()) })
    })
    .succeeded()
}

/// Take the process's App Turn, re-check `allowed`, and set the attribute
/// only if `allowed` still returns `true`, preserving the distinction between
/// a definite refusal (`Action::NotTaken`) and an uncertain error or timeout
/// (`Action::Unsure`) where the write may still have applied.
pub(crate) fn set_attribute_result_if(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Option<Action> {
    write_attribute(element, name, value, allowed).action()
}

/// Set an attribute as `set_attribute_if` does and return the app's raw
/// answer (`CannotComplete` when the App Turn was missed), or `None` when
/// `allowed` aborted the write.
pub(super) fn set_attribute_answer_if(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Option<AXError> {
    write_attribute(element, name, value, allowed).answer()
}

pub(crate) fn window_id(element: &AXUIElement) -> Option<u32> {
    let mut id = 0u32;
    // SAFETY: `element` is a live reference and `id` a live local; the shim writes a window id
    // only when it returns true.
    unsafe { SSAXWindowID(element, &raw mut id) }.then_some(id)
}

/// Chromium and Electron publish a page's elements only once an assistive
/// app asks. Electron and Dia take `AXManualAccessibility`; Chrome refuses
/// it and takes `AXEnhancedUserInterface`, as `VoiceOver` sets it. The page
/// tree comes up to 2 s later: the first time per process, wait for it,
/// at most 3 s, so the first read isn't the toolbar alone.
/// Have a Chromium or Electron app publish its web pages' elements, once,
/// so a hit test finds them.
pub(crate) fn ensure_web_tree(target: WindowTarget) {
    if let Some(window) = window_element(target) {
        ask_for_web_tree(target.pid, &window);
    }
}

pub(super) fn ask_for_web_tree(pid: i32, window: &AXUIElement) {
    static ASKED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    {
        let mut asked = ASKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if asked.contains(&pid) {
            return;
        }
        asked.push(pid);
    }
    if !publish_once(pid) {
        return;
    }
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(3) {
        if web_area(window).is_some_and(|area| !elements_attribute(&area, "AXChildren").is_empty())
        {
            web_tree_ready(pid);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    log::debug!(
        "web tree of {pid} after {} ms",
        started.elapsed().as_millis()
    );
}

/// Apps asked to publish their web pages: whether each is a Chromium or
/// Electron app, when it was asked, and whether its page tree came up.
struct Published {
    web: bool,
    at: std::time::Instant,
    ready: bool,
    /// The app took the request. One busy at its first lookup is asked
    /// again, at most once a second, within the wait for its tree.
    set: bool,
    tried: std::time::Instant,
}

/// How long a request to publish may hold the lookup thread when asked
/// again: a busy app would hold it for `application`'s whole timeout.
const REPUBLISH_TIMEOUT: f32 = 0.1;

static PUBLISHED: std::sync::Mutex<Vec<(i32, Published)>> = std::sync::Mutex::new(Vec::new());

/// How long a page tree takes to come up after it's asked for, at most.
const WEB_TREE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Ask a Chromium or Electron app to publish its pages' elements, once per
/// process. Whether it is one.
pub(super) fn publish_once(pid: i32) -> bool {
    // Known: whether it is a web app, and whether to ask it again.
    let known = {
        let mut published = PUBLISHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        published.iter_mut().find(|(p, _)| *p == pid).map(|(_, p)| {
            let again = p.web
                && !p.set
                && p.tried.elapsed() >= std::time::Duration::from_secs(1)
                && p.at.elapsed() < WEB_TREE_WAIT;
            if again {
                p.tried = std::time::Instant::now();
            }
            (p.web, again)
        })
    };
    match known {
        Some((web, false)) => return web,
        Some((_, true)) => {
            if publish_web_tree(pid, REPUBLISH_TIMEOUT) {
                let mut published = PUBLISHED
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some((_, p)) = published.iter_mut().find(|(p, _)| *p == pid) {
                    // Its page tree comes up from now.
                    p.set = true;
                    p.at = std::time::Instant::now();
                }
            }
            return true;
        }
        None => {}
    }
    let set = publish_web_tree(pid, 1.0);
    let now = std::time::Instant::now();
    let mut published = PUBLISHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, p)) = published.iter().find(|(p, _)| *p == pid) {
        return p.web;
    }
    // Whether it is one comes from its bundle too: an app that times out
    // or fails the first request is still asked again.
    let web = set || crate::mac::app::bundle_of(pid).is_some_and(|b| chromium(&b));
    if published.len() >= 256 {
        published.remove(0);
    }
    published.push((
        pid,
        Published {
            web,
            at: now,
            ready: false,
            set,
            tried: now,
        },
    ));
    web
}

/// Whether a bundle is a Chromium browser or an Electron app.
fn chromium(bundle: &std::path::Path) -> bool {
    crate::mac::app::handles_web(bundle)
        || bundle
            .join("Contents/Frameworks/Electron Framework.framework")
            .exists()
}

pub(super) fn web_tree_ready(pid: i32) {
    let mut published = PUBLISHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, p)) = published.iter_mut().find(|(p, _)| *p == pid) {
        p.ready = true;
    }
}

/// Whether `pid` is a Chromium or Electron app whose page tree may not be
/// up yet: asked for less than `WEB_TREE_WAIT` ago and not seen since.
pub(super) fn web_tree_pending(pid: i32) -> bool {
    let published = PUBLISHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    published
        .iter()
        .find(|(p, _)| *p == pid)
        .is_some_and(|(_, p)| p.web && !p.ready && p.at.elapsed() < WEB_TREE_WAIT)
}

/// Ask a Chromium or Electron app to publish its pages' elements: whether
/// it took the request. Dia 1.58 answers kAXErrorNotImplemented to
/// `AXEnhancedUserInterface` and keeps it false, and its page elements list
/// no `AXPress` either way (`diapress`, #222).
fn publish_web_tree(pid: i32, timeout: f32) -> bool {
    let app = application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value
    // on it.
    unsafe { app.set_messaging_timeout(timeout) };
    set_attribute(&app, "AXManualAccessibility", CFBoolean::new(true))
        || (crate::mac::app::bundle_of(pid).is_some_and(|b| crate::mac::app::handles_web(&b))
            // Chrome applies it but answers an error.
            && {
                set_attribute(&app, "AXEnhancedUserInterface", CFBoolean::new(true));
                true
            })
}

/// An app's boolean attribute such as `AXEnhancedUserInterface`: None where
/// it doesn't say.
pub(crate) fn app_flag(pid: i32, name: &str) -> Option<bool> {
    attribute(&application(pid), name)
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
}

/// Set an app's `AXEnhancedUserInterface`: whether it answered success.
/// Chrome applies it and answers an error, so read it back to know.
pub(crate) fn set_enhanced_ui(pid: i32, on: bool) -> bool {
    set_attribute(
        &application(pid),
        "AXEnhancedUserInterface",
        CFBoolean::new(on),
    )
}

/// When a run of accessibility reads must end.
pub(super) struct Budget(pub(super) std::time::Instant);

impl Budget {
    /// Let `element`'s next read wait only what is left; false once
    /// nothing is.
    pub(super) fn arm(&self, element: &AXUIElement) -> bool {
        let left = self.0.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        // SAFETY: `element` is a live AX element, and setting its messaging timeout only stores
        // the value on it.
        unsafe { element.set_messaging_timeout(left.as_secs_f32().max(0.01)) };
        true
    }

    pub(super) fn over(&self) -> bool {
        std::time::Instant::now() >= self.0
    }
}

pub(super) const ITEM_NAMES: [&str; 4] = ["AXRole", "AXValue", "AXTitle", "AXChildren"];
pub(super) const BELONGS_NAMES: [&str; 2] = ["AXRole", "AXWindow"];
pub(super) const NEW_WINDOW_NAMES: [&str; 4] = [
    "AXTitle",
    "AXChildren",
    "AXMenuItemCmdChar",
    "AXMenuItemCmdModifiers",
];
pub(super) const DOCK_NAMES: [&str; 4] = ["AXRole", "AXSubrole", "AXTitle", "AXParent"];
/// An attribute's value: None when the app says it has none, the error
/// when it gave no answer, as one that times out.
pub(super) fn try_attribute(
    element: &AXUIElement,
    name: &str,
) -> Result<Option<CFRetained<CFType>>, AXError> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `name` is a live CFString and `value` a live local out-pointer that starts null; AX
    // writes an owned CFType into it on success.
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    match error {
        // SAFETY: `value` was checked non-null above, and AX wrote an owned (+1) CFType there,
        // which the `CFRetained` now releases.
        AXError::Success if !value.is_null() => Ok(Some(unsafe {
            CFRetained::from_raw(NonNull::new_unchecked(value.cast_mut()))
        })),
        AXError::Success | AXError::NoValue | AXError::AttributeUnsupported => Ok(None),
        error => Err(error),
    }
}

pub(crate) fn same(a: &AXUIElement, b: &AXUIElement) -> bool {
    let (a, b): (&CFType, &CFType) = (a, b);
    a == b
}

/// The process that owns an accessibility element.
pub(crate) fn pid_of(element: &AXUIElement) -> Option<i32> {
    let mut pid = 0;
    // SAFETY: `pid` is a live local, so the out-pointer is valid; AX writes it only on success.
    (unsafe { element.pid(NonNull::from(&mut pid)) } == AXError::Success).then_some(pid)
}

const NAMES: [&str; 10] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXEnabled",
    "AXFocused",
    "AXPosition",
    "AXSize",
    "AXChildren",
];
thread_local! {
    static NAMES_ARRAY: CFRetained<CFArray<CFString>> = {
        let names: Vec<CFRetained<CFString>> =
            NAMES.iter().map(|n| CFString::from_static_str(n)).collect();
        CFArray::from_retained_objects(&names)
    };
    pub(super) static MENU_NAMES_ARRAY: CFRetained<CFArray<CFString>> = {
        let names: Vec<CFRetained<CFString>> =
            MENU_NAMES.iter().map(|n| CFString::from_static_str(n)).collect();
        CFArray::from_retained_objects(&names)
    };
    pub(super) static ITEM_NAMES_ARRAY: CFRetained<CFArray<CFString>> = {
        let names: Vec<CFRetained<CFString>> =
            ITEM_NAMES.iter().map(|n| CFString::from_static_str(n)).collect();
        CFArray::from_retained_objects(&names)
    };
    pub(super) static BELONGS_NAMES_ARRAY: CFRetained<CFArray<CFString>> = {
        let names: Vec<CFRetained<CFString>> =
            BELONGS_NAMES.iter().map(|n| CFString::from_static_str(n)).collect();
        CFArray::from_retained_objects(&names)
    };
    pub(super) static NEW_WINDOW_NAMES_ARRAY: CFRetained<CFArray<CFString>> = {
        let names: Vec<CFRetained<CFString>> =
            NEW_WINDOW_NAMES.iter().map(|n| CFString::from_static_str(n)).collect();
        CFArray::from_retained_objects(&names)
    };
    pub(super) static DOCK_NAMES_ARRAY: CFRetained<CFArray<CFString>> = {
        let names: Vec<CFRetained<CFString>> =
            DOCK_NAMES.iter().map(|n| CFString::from_static_str(n)).collect();
        CFArray::from_retained_objects(&names)
    };
}

pub(super) fn multiple_values(element: &AXUIElement) -> Option<Vec<CFRetained<CFType>>> {
    multiple_values_with(element, &NAMES, &NAMES_ARRAY)
}

pub(super) fn multiple_values_with(
    element: &AXUIElement,
    expected: &[&str],
    cache: &'static std::thread::LocalKey<CFRetained<CFArray<CFString>>>,
) -> Option<Vec<CFRetained<CFType>>> {
    multiple_values_result(element, expected, cache).ok()
}

pub(super) fn multiple_values_result(
    element: &AXUIElement,
    expected: &[&str],
    cache: &'static std::thread::LocalKey<CFRetained<CFArray<CFString>>>,
) -> Result<Vec<CFRetained<CFType>>, AXError> {
    let mut raw: *const CFArray = std::ptr::null();
    // SAFETY: `names` is a live CFArray of CFStrings, the options are plain flags, and `raw` is a
    // live local out-pointer that starts null; AX writes an owned CFArray into it.
    let error = cache.with(|names| unsafe {
        element.copy_multiple_attribute_values(
            names.as_opaque(),
            objc2_application_services::AXCopyMultipleAttributeOptions(0),
            NonNull::from(&mut raw),
        )
    });
    if error != AXError::Success {
        return Err(error);
    }
    if raw.is_null() {
        return Err(AXError::Failure);
    }
    let array: CFRetained<CFArray> =
        // SAFETY: `raw` was checked non-null above, and AX wrote an owned (+1) CFArray there,
        // which the `CFRetained` now releases.
        unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw.cast_mut())) };
    // SAFETY: `CFArray<T>` is a typed view of the same object for every `T`, and AX array
    // attributes hold CFTypes; the view lives no longer than the array it borrows.
    let array: &CFArray<CFType> = unsafe { &*(&raw const *array).cast::<CFArray<CFType>>() };
    let values = array.to_vec();
    if values.len() == expected.len() {
        Ok(values)
    } else {
        Err(AXError::Failure)
    }
}
