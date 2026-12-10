use super::Element;
use super::actions::Action;
use super::menus::MENU_NAMES;
use super::tree::web_area;
use super::window::window_element;
use crate::model::WindowTarget;
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType};
use std::ptr::NonNull;

unsafe extern "C" {
    /// _AXUIElementGetWindow, through the shim: the CGWindowID behind an AX window.
    fn SSAXWindowID(element: &AXUIElement, out: *mut u32) -> bool;
}

pub fn is_trusted() -> bool {
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

/// Wait at most 1 s for any app to answer, not the default 6 s. Set on
/// the system-wide element, the timeout applies to every element.
pub fn set_global_timeout() {
    unsafe { AXUIElement::new_system_wide().set_messaging_timeout(1.0) };
}

/// The pid of the app with keyboard focus, which may not be the frontmost
/// one: a launcher panel such as Spotlight's takes keys from behind it.
pub fn focused_app_pid() -> Option<i32> {
    let system = unsafe { AXUIElement::new_system_wide() };
    let app = element_attribute(&system, "AXFocusedApplication")?;
    let mut pid = 0;
    let ok = unsafe { app.pid(NonNull::from(&mut pid)) } == AXError::Success;
    ok.then_some(pid)
}

/// An app's root element. A busy or modal app would otherwise hold each call
/// for 6 s.
pub fn application(pid: i32) -> Element {
    let app = unsafe { AXUIElement::new_application(pid) };
    unsafe { app.set_messaging_timeout(1.0) };
    app
}

pub fn attribute(element: &AXUIElement, name: &str) -> Option<CFRetained<CFType>> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if error != AXError::Success || value.is_null() {
        return None;
    }
    Some(unsafe { CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType)) })
}

pub fn element_attribute(element: &AXUIElement, name: &str) -> Option<Element> {
    attribute(element, name)?.downcast::<AXUIElement>().ok()
}

/// Read an element attribute, distinguishing genuine absence (`Ok(None)` for
/// `AXError::NoValue` / `AXError::AttributeUnsupported`) from AX read errors
/// such as timeouts or `CannotComplete` (`Err(error)`).
pub fn try_element_attribute(
    element: &AXUIElement,
    name: &str,
) -> Result<Option<Element>, AXError> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if matches!(error, AXError::NoValue | AXError::AttributeUnsupported)
        || (error == AXError::Success && value.is_null())
    {
        return Ok(None);
    }
    if error != AXError::Success {
        return Err(error);
    }
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType)) };
    value
        .downcast::<AXUIElement>()
        .map(Some)
        .map_err(|_| AXError::Failure)
}

pub fn elements_attribute(element: &AXUIElement, name: &str) -> Vec<Element> {
    attribute(element, name)
        .map(|v| elements(&v))
        .unwrap_or_default()
}

/// The elements, or the error when the app gave no answer, as a busy one
/// doesn't within the messaging timeout. An attribute without a value is
/// an empty list.
pub fn try_elements_attribute(element: &AXUIElement, name: &str) -> Result<Vec<Element>, AXError> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if error == AXError::NoValue || error == AXError::Success && value.is_null() {
        return Ok(Vec::new());
    }
    if error != AXError::Success {
        return Err(error);
    }
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType)) };
    Ok(elements(&value))
}

pub(super) fn elements(value: &CFType) -> Vec<Element> {
    let Some(array) = value.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    let array: &CFArray<CFType> = unsafe { &*(array as *const CFArray as *const CFArray<CFType>) };
    array
        .to_vec()
        .into_iter()
        .filter_map(|v| v.downcast::<AXUIElement>().ok())
        .collect()
}

pub fn string_attribute(element: &AXUIElement, name: &str) -> Option<String> {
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
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if matches!(error, AXError::NoValue | AXError::AttributeUnsupported)
        || (error == AXError::Success && value.is_null())
    {
        return Ok(None);
    }
    if error != AXError::Success {
        return Err(error);
    }
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType)) };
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
pub enum StringRead {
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
pub const MIN_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(10);

/// Read a string attribute bounded by an absolute `deadline` without mutating
/// the messaging timeout on `element` (which may be shared across overlapping
/// calls via the numbered-element cache). Callers bound wall-clock latency
/// off-thread via `deadline` while the global 1 s AX timeout caps any hung IPC.
/// Returns `StringRead::Unavailable` immediately without calling Accessibility
/// when less than `MIN_READ_TIMEOUT` remains.
pub fn try_string_attribute_until(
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
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if std::time::Instant::now() >= deadline {
        if error == AXError::Success && !value.is_null() {
            let _ = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType)) };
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
    let value = unsafe { CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType)) };
    match value.downcast_ref::<CFString>() {
        Some(s) => StringRead::Text(s.to_string()),
        None => StringRead::NoValue,
    }
}

/// Whether the app lets clients change the attribute.
pub fn settable(element: &AXUIElement, name: &str) -> bool {
    let name = CFString::from_str(name);
    let mut settable: u8 = 0;
    let error = unsafe { element.is_attribute_settable(&name, NonNull::from(&mut settable)) };
    error == AXError::Success && settable != 0
}

/// A mutation into a process goes in its App Turn (ADR 0030): from a
/// display's input thread it takes the turn, from elsewhere it waits out a
/// real-input loan. False when it may not go in.
pub(super) fn input_turn(element: &AXUIElement) -> bool {
    let mut pid = 0;
    unsafe { element.pid(NonNull::from(&mut pid)) };
    crate::mac::app_turn::take(pid, agent_screen_model::app_turn::What::Pointer)
}

pub fn set_attribute(element: &AXUIElement, name: &str, value: &CFType) -> bool {
    set_attribute_answer(element, name, value) == AXError::Success
}

/// Take the process's App Turn, re-check `allowed`, and set the attribute
/// only if `allowed` still returns `true`. Returns `None` when aborted by
/// `allowed` without touching Accessibility.
pub fn set_attribute_if(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    if !input_turn(element) {
        return None;
    }
    if !allowed() {
        return None;
    }
    let name = CFString::from_str(name);
    Some(unsafe { element.set_attribute_value(&name, value) } == AXError::Success)
}

/// Take the process's App Turn, then compute the attribute value (or abort by
/// returning `None`) after App Turn admission so both the guard check and the
/// value itself reflect post-App-Turn state immediately before writing.
pub(super) fn set_computed_attribute_if<T: AsRef<CFType>>(
    element: &AXUIElement,
    name: &str,
    compute: impl FnOnce() -> Option<T>,
) -> Option<bool> {
    if !input_turn(element) {
        return None;
    }
    let value = compute()?;
    let name = CFString::from_str(name);
    Some(unsafe { element.set_attribute_value(&name, value.as_ref()) } == AXError::Success)
}

/// Take the process's App Turn, re-check `allowed`, and set the attribute
/// only if `allowed` still returns `true`, preserving the distinction between
/// a definite refusal (`Action::NotTaken`) and an uncertain error or timeout
/// (`Action::Unsure`) where the write may still have applied.
pub fn set_attribute_result_if(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Option<Action> {
    if !input_turn(element) {
        return None;
    }
    if !allowed() {
        return None;
    }
    let name = CFString::from_str(name);
    Some(match unsafe { element.set_attribute_value(&name, value) } {
        AXError::Success => Action::Done,
        AXError::ActionUnsupported
        | AXError::AttributeUnsupported
        | AXError::IllegalArgument
        | AXError::InvalidUIElement
        | AXError::NoValue => Action::NotTaken,
        error => Action::Unsure(error),
    })
}

/// Set an attribute and return the app's answer.
fn set_attribute_answer(element: &AXUIElement, name: &str, value: &CFType) -> AXError {
    if !input_turn(element) {
        return AXError::CannotComplete;
    }
    let name = CFString::from_str(name);
    unsafe { element.set_attribute_value(&name, value) }
}

/// Take the process's App Turn, re-check `allowed`, and set the attribute
/// only if `allowed` still returns `true`, returning `None` when aborted
/// before mutating Accessibility.
pub(super) fn set_attribute_answer_if(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Option<AXError> {
    if !input_turn(element) {
        return Some(AXError::CannotComplete);
    }
    if !allowed() {
        return None;
    }
    let name = CFString::from_str(name);
    Some(unsafe { element.set_attribute_value(&name, value) })
}

pub fn window_id(element: &AXUIElement) -> Option<u32> {
    let mut id = 0u32;
    unsafe { SSAXWindowID(element, &mut id) }.then_some(id)
}

/// Chromium and Electron publish a page's elements only once an assistive
/// app asks. Electron and Dia take AXManualAccessibility; Chrome refuses
/// it and takes AXEnhancedUserInterface, as VoiceOver sets it. The page
/// tree comes up to 2 s later: the first time per process, wait for it,
/// at most 3 s, so the first read isn't the toolbar alone.
/// Have a Chromium or Electron app publish its web pages' elements, once,
/// so a hit test finds them.
pub fn ensure_web_tree(target: WindowTarget) {
    if let Some(window) = window_element(target) {
        ask_for_web_tree(target.pid, &window);
    }
}

pub(super) fn ask_for_web_tree(pid: i32, window: &AXUIElement) {
    static ASKED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    {
        let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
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
                let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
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
    let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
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
    let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, p)) = published.iter_mut().find(|(p, _)| *p == pid) {
        p.ready = true;
    }
}

/// Whether `pid` is a Chromium or Electron app whose page tree may not be
/// up yet: asked for less than `WEB_TREE_WAIT` ago and not seen since.
pub(super) fn web_tree_pending(pid: i32) -> bool {
    let published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
    published
        .iter()
        .find(|(p, _)| *p == pid)
        .is_some_and(|(_, p)| p.web && !p.ready && p.at.elapsed() < WEB_TREE_WAIT)
}

/// Ask a Chromium or Electron app to publish its pages' elements: whether
/// it took the request. Dia 1.58 answers kAXErrorNotImplemented to
/// AXEnhancedUserInterface and keeps it false, and its page elements list
/// no AXPress either way (`diapress`, #222).
fn publish_web_tree(pid: i32, timeout: f32) -> bool {
    let app = application(pid);
    unsafe { app.set_messaging_timeout(timeout) };
    set_attribute(&app, "AXManualAccessibility", CFBoolean::new(true))
        || (crate::mac::app::bundle_of(pid).is_some_and(|b| crate::mac::app::handles_web(&b))
            // Chrome applies it but answers an error.
            && {
                set_attribute(&app, "AXEnhancedUserInterface", CFBoolean::new(true));
                true
            })
}

/// An app's boolean attribute such as AXEnhancedUserInterface: None where
/// it doesn't say.
pub fn app_flag(pid: i32, name: &str) -> Option<bool> {
    attribute(&application(pid), name)
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.as_bool()))
}

/// Set an app's AXEnhancedUserInterface: whether it answered success.
/// Chrome applies it and answers an error, so read it back to know.
pub fn set_enhanced_ui(pid: i32, on: bool) -> bool {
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
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    match error {
        AXError::Success if !value.is_null() => Ok(Some(unsafe {
            CFRetained::from_raw(NonNull::new_unchecked(value as *mut CFType))
        })),
        AXError::Success | AXError::NoValue | AXError::AttributeUnsupported => Ok(None),
        error => Err(error),
    }
}

pub fn same(a: &AXUIElement, b: &AXUIElement) -> bool {
    let (a, b): (&CFType, &CFType) = (a, b);
    a == b
}

/// The process that owns an accessibility element.
pub fn pid_of(element: &AXUIElement) -> Option<i32> {
    let mut pid = 0;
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
        unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw as *mut CFArray)) };
    let array: &CFArray<CFType> =
        unsafe { &*(&*array as *const CFArray as *const CFArray<CFType>) };
    let values = array.to_vec();
    if values.len() == expected.len() {
        Ok(values)
    } else {
        Err(AXError::Failure)
    }
}
