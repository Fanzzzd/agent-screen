use super::actions::{Action, element_at, element_at_in, perform};
use super::ffi::{
    BELONGS_NAMES, BELONGS_NAMES_ARRAY, application, attribute, element_attribute,
    elements_attribute, face_from, multiple_values_result, pid_of, set_attribute, set_attribute_if,
    set_attribute_result_if, string_attribute, string_from_slot, try_attribute,
    try_element_attribute, try_elements_attribute, try_string_attribute, window_id,
};
use super::placement::MoveError;
use super::{Element, SnapshotError, file_url_path};
use crate::model::{Rect, WindowTarget};
use crate::numbers::{Face, Live};
use agent_screen_model::hosted_panel::Sheet;
use agent_screen_model::model::Placed;
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFBoolean, CFRetained, CFType, CGPoint, CGSize};
use std::ffi::c_void;
use std::ptr::NonNull;

/// The top-level `AXWindow` for `target`: `window_element(target)` itself, or
/// when `target` is a modal sheet (`NSWindow.beginSheet`), the parent
/// `AXWindow` the sheet is attached to (#205).
pub(crate) fn host_window_element(target: WindowTarget) -> Option<Element> {
    let mut el = window_or_sheet(target)?;
    for _ in 0..16 {
        // SAFETY: `el` is a live AX element, and setting its messaging timeout only stores the value on it.
        unsafe { el.set_messaging_timeout(0.1) };
        if pid_of(&el) == Some(target.pid)
            && string_attribute(&el, "AXRole").as_deref() == Some("AXWindow")
            && window_id(&el).is_some()
        {
            return Some(el);
        }
        el = element_attribute(&el, "AXParent")?;
    }
    None
}

/// Top-level `AXWindow` target for `target`, resolving an attached `AXSheet`
/// to its parent host window and falling back to `target`.
pub(crate) fn host_window_target(target: WindowTarget) -> WindowTarget {
    host_window_element(target)
        .and_then(|w| window_id(&w))
        .map(|window_id| WindowTarget {
            pid: target.pid,
            window_id,
        })
        .unwrap_or(target)
}

/// Whether `target` is minimized or in native macOS full-screen mode.
pub(crate) fn is_minimized_or_fullscreen(target: WindowTarget) -> bool {
    let Some(w) = window_element(target) else {
        return false;
    };
    // SAFETY: `w` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { w.set_messaging_timeout(0.1) };
    let flag = |name: &str| {
        attribute(&w, name)
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
            .unwrap_or(false)
    };
    flag("AXMinimized")
        || flag("AXFullScreen")
        || string_attribute(&w, "AXSubrole").as_deref() == Some("AXFullScreenWindow")
}

/// Whether a window says it is its app's main window, None when the app
/// doesn't answer within 0.15 s.
pub(crate) fn is_main(target: WindowTarget) -> Option<bool> {
    let window = host_window_element(target)?;
    // SAFETY: `window` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { window.set_messaging_timeout(0.15) };
    attribute(&window, "AXMain").and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
}

pub(crate) fn make_main(target: WindowTarget) -> bool {
    host_window_element(target).is_some_and(|w| set_attribute(&w, "AXMain", CFBoolean::new(true)))
}

/// As `make_main`, but re-checks `allowed()` after host window resolution and
/// App Turn acquisition immediately before writing `AXMain`.
pub(crate) fn make_main_if(target: WindowTarget, allowed: impl FnOnce() -> bool) -> bool {
    host_window_element(target).is_some_and(|w| {
        set_attribute_result_if(&w, "AXMain", CFBoolean::new(true), allowed) == Some(Action::Done)
    })
}

fn point_value(value: &CFType) -> Option<CGPoint> {
    let value = value.downcast_ref::<AXValue>()?;
    let mut point = CGPoint::default();
    // SAFETY: the AXValue holds a `CGPoint`, and the out-pointer is a live local of the matching struct, so the call writes only that many bytes.
    unsafe {
        value.value(
            AXValueType::CGPoint,
            NonNull::from(&mut point).cast::<c_void>(),
        )
    }
    .then_some(point)
}

pub(super) fn size_value(value: &CFType) -> Option<CGSize> {
    let value = value.downcast_ref::<AXValue>()?;
    let mut size = CGSize::default();
    // SAFETY: the AXValue holds a `CGSize`, and the out-pointer is a live local of the matching struct, so the call writes only that many bytes.
    unsafe {
        value.value(
            AXValueType::CGSize,
            NonNull::from(&mut size).cast::<c_void>(),
        )
    }
    .then_some(size)
}

pub(super) fn frame_from(position: &CFType, size: &CFType) -> Option<Rect> {
    let p = point_value(position)?;
    let s = size_value(size)?;
    Some(Rect::new(p.x, p.y, s.width, s.height))
}

/// Global frame of an element, top-left origin.
pub(crate) fn frame(element: &AXUIElement) -> Option<Rect> {
    let position = attribute(element, "AXPosition")?;
    let size = attribute(element, "AXSize")?;
    frame_from(&position, &size)
}

/// The element's place, inside every scroll area around it and the window,
/// sheet, popover or menu it is in, which may reach past the next one out.
pub(crate) fn placed(element: &AXUIElement) -> Option<Placed> {
    const DEEP: usize = 64;
    let mut placed = Placed::new(frame(element)?)?;
    let mut next = element_attribute(element, "AXParent");
    for _ in 0..DEEP {
        let Some(around) = next.filter(|_| placed.shown().is_some()) else {
            break;
        };
        let role = string_attribute(&around, "AXRole").unwrap_or_default();
        let own = matches!(
            role.as_str(),
            "AXWindow" | "AXSheet" | "AXDrawer" | "AXPopover" | "AXMenu"
        );
        if (own || role == "AXScrollArea")
            && let Some(clip) = frame(&around)
        {
            placed = placed.inside(clip);
        }
        if own {
            break;
        }
        next = element_attribute(&around, "AXParent");
    }
    Some(placed)
}

/// The frame, None when the app says the element has none, the error when
/// it gave no answer.
pub(super) fn try_frame(element: &AXUIElement) -> Result<Option<Rect>, AXError> {
    let (Some(position), Some(size)) = (
        try_attribute(element, "AXPosition")?,
        try_attribute(element, "AXSize")?,
    ) else {
        return Ok(None);
    };
    frame_from(&position, &size)
        .map(Some)
        .ok_or(AXError::Failure)
}

pub(super) fn ax_value<T>(kind: AXValueType, value: &T) -> Option<CFRetained<AXValue>> {
    // SAFETY: `value` is a live reference to the struct that `kind` describes, and `AXValueCreate` copies it.
    unsafe { AXValue::new(kind, NonNull::from(value).cast::<c_void>()) }
}

pub(crate) fn set_position(element: &AXUIElement, x: f64, y: f64) -> bool {
    ax_value(AXValueType::CGPoint, &CGPoint::new(x, y))
        .is_some_and(|v| set_attribute(element, "AXPosition", &v))
}

pub(super) fn set_position_if(
    element: &AXUIElement,
    x: f64,
    y: f64,
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    let v = ax_value(AXValueType::CGPoint, &CGPoint::new(x, y))?;
    set_attribute_if(element, "AXPosition", &v, allowed)
}

pub(crate) fn set_size(element: &AXUIElement, width: f64, height: f64) -> bool {
    ax_value(AXValueType::CGSize, &CGSize::new(width, height))
        .is_some_and(|v| set_attribute(element, "AXSize", &v))
}

pub(super) fn set_size_if(
    element: &AXUIElement,
    width: f64,
    height: f64,
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    let v = ax_value(AXValueType::CGSize, &CGSize::new(width, height))?;
    set_attribute_if(element, "AXSize", &v, allowed)
}

// MARK: Windows

/// The AX element of a window, matched by window id.
/// Unhide an app, whatever its activation policy, without activating it.
pub(crate) fn show_app(pid: i32) {
    set_attribute(&application(pid), "AXHidden", CFBoolean::new(false));
}

/// Like `show_app`, re-checking `still_valid()` before and after waiting for
/// the App Turn so an ended display or Takeover never writes `AXHidden` past
/// cancellation.
pub(crate) fn show_app_if(pid: i32, still_valid: impl Fn() -> bool) -> Option<bool> {
    set_attribute_if(
        &application(pid),
        "AXHidden",
        CFBoolean::new(false),
        still_valid,
    )
}

/// Whether a window is an ordinary one, not a panel, dialog or borderless
/// list: its Accessibility subrole is `AXStandardWindow`. A query timeout or
/// a missing window is `None`, apart from another subrole's `Some(false)`, so focus checks never treat an AX timeout on a user-opened
/// Cmd+N window as a confirmed modal dialog.
pub(crate) fn window_is_standard(target: WindowTarget) -> Option<bool> {
    let app = application(target.pid);
    input_timeout(&app);
    let w = input_window(&app, target.window_id)?;
    match try_string_attribute(&w, "AXSubrole") {
        Ok(Some(subrole)) => Some(subrole == "AXStandardWindow"),
        // Missing/unsupported `AXSubrole` (`Ok(None)`) or AX timeout (`Err(_)`)
        // cannot prove the window is a non-standard dialog/sheet.
        Ok(None) | Err(_) => None,
    }
}

/// Whether a window is a document the user can work beside: an ordinary one
/// (`window_is_standard`) that isn't modal. None when the app doesn't say.
pub(crate) fn window_is_document(target: WindowTarget) -> Option<bool> {
    let app = application(target.pid);
    input_timeout(&app);
    let w = input_window(&app, target.window_id)?;
    let modal = || {
        attribute(&w, "AXModal").and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
    };
    let subrole = try_string_attribute(&w, "AXSubrole").ok()??;
    Some(subrole == "AXStandardWindow" && modal() != Some(true))
}

fn input_timeout(element: &AXUIElement) {
    // SAFETY: The element is live and the timeout is stored on this reference.
    unsafe { element.set_messaging_timeout(0.15) };
}

fn input_window(app: &AXUIElement, id: u32) -> Option<Element> {
    try_elements_attribute(app, "AXWindows")
        .ok()?
        .into_iter()
        .find(|w| {
            input_timeout(w);
            window_id(w) == Some(id)
        })
}

/// What a quick AX probe read for a window's role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickRole {
    /// Its role reads `AXWindow`.
    Window,
    /// `AXRole` could not be read within the quick timeout.
    Undescribed,
    /// Its role read as something other than `AXWindow` (such as `AXSheet`).
    Other,
}

/// A window as [`windows_quick`] lists it.
pub(crate) struct QuickWindow {
    pub id: u32,
    pub frame: Option<Rect>,
    /// Its role reads `AXWindow`.
    pub described: bool,
    pub role: QuickRole,
}

/// Result of a quick `AXWindows` probe, including whether any element lacked a
/// readable window ID.
pub(crate) struct QuickWindows {
    pub windows: Vec<QuickWindow>,
    pub incomplete: bool,
}

/// App `pid`'s windows with their numbers, or None while the app doesn't
/// answer within 0.15 s, as one whose main thread is busy. Also reports
/// whether any element in `AXWindows` failed to yield a window ID.
pub(crate) fn windows_quick_status(pid: i32) -> Option<QuickWindows> {
    let app = application(pid);
    input_timeout(&app);
    let raw = try_elements_attribute(&app, "AXWindows").ok()?;
    let mut windows = Vec::with_capacity(raw.len());
    let mut incomplete = false;
    for w in raw {
        input_timeout(&w);
        let Some(id) = window_id(&w) else {
            incomplete = true;
            continue;
        };
        let role = match string_attribute(&w, "AXRole").as_deref() {
            Some("AXWindow") => QuickRole::Window,
            Some(_) => QuickRole::Other,
            None => QuickRole::Undescribed,
        };
        windows.push(QuickWindow {
            id,
            frame: frame(&w),
            described: role == QuickRole::Window,
            role,
        });
    }
    Some(QuickWindows {
        windows,
        incomplete,
    })
}

/// App `pid`'s windows with their numbers, or None while the app doesn't
/// answer within 0.15 s, as one whose main thread is busy. A window whose
/// number it doesn't give is left out.
pub(crate) fn windows_quick(pid: i32) -> Option<Vec<QuickWindow>> {
    windows_quick_status(pid).map(|status| status.windows)
}

/// Only a complete `AXWindows` reply can establish that the app omitted a window.
pub(crate) fn omits_window(target: WindowTarget) -> bool {
    let app = application(target.pid);
    input_timeout(&app);
    let Ok(Some(value)) = try_attribute(&app, "AXWindows") else {
        return false;
    };
    let Some(array) = value.downcast_ref::<objc2_core_foundation::CFArray>() else {
        return false;
    };
    let windows = super::ffi::elements(&value);
    windows.len() == array.len()
        && windows.iter().all(|window| {
            input_timeout(window);
            window_id(window).is_some_and(|id| id != 0 && id != target.window_id)
        })
}

pub(crate) fn window_element(target: WindowTarget) -> Option<Element> {
    elements_attribute(&application(target.pid), "AXWindows")
        .into_iter()
        .find(|w| window_id(w) == Some(target.window_id))
}

/// The window's element, or for one the app doesn't list, as a file panel
/// a browser shows as a sheet of one of its windows, the sheet or window
/// at its center. For reading and typing into it, not for moving it.
pub(crate) fn window_or_sheet(target: WindowTarget) -> Option<Element> {
    window_element(target).or_else(|| sheet_element(target))
}

fn sheet_element(target: WindowTarget) -> Option<Element> {
    let bounds = crate::mac::cg::on_screen_windows()
        .into_iter()
        .find(|w| w.target == target)?
        .bounds;
    let mut element = element_at(target.pid, bounds.mid())?;
    for _ in 0..64 {
        match string_attribute(&element, "AXRole").as_deref() {
            Some("AXSheet" | "AXWindow") => return Some(element),
            _ => element = element_attribute(&element, "AXParent")?,
        }
    }
    None
}

/// The window an element is in.
pub(crate) fn window_of(element: &AXUIElement) -> Option<u32> {
    window_id(&*element_attribute(element, "AXWindow")?)
}

/// Whether an element is in a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Belongs {
    Here(Live),
    Gone,
    /// The app didn't answer within the messaging timeout, as a busy app
    /// doesn't, or failed to say how the element looks.
    Unanswered,
}

impl Belongs {
    /// Whether a tree can start here. An app that doesn't answer may still
    /// have the element.
    pub(crate) fn as_root(&self) -> Result<(), SnapshotError> {
        match self {
            Self::Here(_) => Ok(()),
            Self::Gone => Err(SnapshotError::RootUnavailable),
            Self::Unanswered => Err(SnapshotError::WindowUnavailable),
        }
    }
}

/// Validate a retained number before a scoped read or action. Partial
/// snapshots cannot infer that an unvisited element disappeared.
pub(crate) fn in_window(element: &AXUIElement, target: WindowTarget, allow_menu: bool) -> bool {
    matches!(place_in(element, target, allow_menu), Ok(Some(_)))
}

/// Whether `element` is in the window, with how both look now.
pub(crate) fn belongs(element: &AXUIElement, target: WindowTarget, allow_menu: bool) -> Belongs {
    let (face, window) = match place_in(element, target, allow_menu) {
        Ok(Some(found)) => found,
        Ok(None) => return Belongs::Gone,
        Err(_) => return Belongs::Unanswered,
    };
    let Ok(face) = face else {
        return Belongs::Unanswered;
    };
    let title = match window.map(|w| try_string_attribute(&w, "AXTitle")) {
        Some(Ok(title)) => title,
        Some(Err(AXError::InvalidUIElement)) => return Belongs::Gone,
        Some(Err(_)) => return Belongs::Unanswered,
        None => None,
    };
    Belongs::Here(Live { face, title })
}

/// An element's role and face from its `BELONGS_NAMES` slots. The outer error
/// is a role the app failed to give.
fn described(values: &[CFRetained<CFType>]) -> Result<(String, Result<Face, AXError>), AXError> {
    let role = string_from_slot(&values[0])?.unwrap_or_else(|| Face::UNKNOWN.into());
    let face = face_from([&values[0], &values[1], &values[2], &values[3]]);
    Ok((role, face))
}

/// See [`place_in`].
type Place = (Result<Face, AXError>, Option<Element>);

/// The element's face, if the app answered for all of it, with the window
/// it is in, which a menu's element lacks. The error is an app that didn't
/// answer.
fn place_in(
    element: &AXUIElement,
    target: WindowTarget,
    allow_menu: bool,
) -> Result<Option<Place>, AXError> {
    let mut pid = 0;
    // SAFETY: `pid` is a live local, so the out-pointer is valid; AX writes it only on success.
    if unsafe { element.pid(NonNull::from(&mut pid)) } != AXError::Success
        || (pid != target.pid && !crate::mac::cg::is_remote_view_service(pid))
    {
        return Ok(None);
    }
    let values = match multiple_values_result(element, &BELONGS_NAMES, &BELONGS_NAMES_ARRAY) {
        Ok(v) => v,
        Err(why @ AXError::CannotComplete) => return Err(why),
        Err(_) => return Ok(None),
    };
    let (role, face) = described(&values)?;
    if allow_menu
        && pid == target.pid
        && matches!(role.as_str(), "AXMenuBarItem" | "AXMenuItem" | "AXMenu")
    {
        return Ok(Some((face, None)));
    }
    let Some(window) = window_or_sheet(target) else {
        return Ok(None);
    };
    let owner_window = values[4]
        .downcast_ref::<AXUIElement>()
        // SAFETY: `w` is a live reference, so the pointer is non-null and valid; `retain` takes its own reference.
        .map(|w| unsafe { CFRetained::retain(NonNull::from(w)) });
    if owner_window.is_some_and(|owner| owner == window) {
        return Ok(Some((face, Some(window))));
    }
    // SAFETY: `element` is a live reference, so the pointer is non-null and valid; `retain` takes its own reference.
    let element = unsafe { CFRetained::retain(NonNull::from(element)) };
    // Some web elements expose only AXParent. Both must name this live window.
    let within =
        agent_screen_model::tree::within(element, &window, |e| element_attribute(e, "AXParent"));
    Ok(within.then_some((face, Some(window))))
}

/// Whether a global point is on the title bar or toolbar background of a
/// window, where a drag moves the window: near its top, with no control,
/// text or web content there. Toolkits name that background differently,
/// such as the window itself, a toolbar, a tab strip background inside a
/// toolbar, or `SwiftUI`'s hosting view. WindowServer moves a window for real
/// mouse drags only, so drags made for an agent, or through the Viewer, move
/// it through here.
pub(crate) fn on_title_bar(target: WindowTarget, bounds: Rect, at: (f64, f64)) -> bool {
    if !in_title_strip(bounds, at) {
        return false;
    }
    let app = application(target.pid);
    input_timeout(&app);
    let Some(element) = element_at_in(&app, at) else {
        return false;
    };
    title_bar_element(target, bounds, at, element)
}

pub(crate) fn title_bar_element(
    target: WindowTarget,
    bounds: Rect,
    at: (f64, f64),
    mut element: Element,
) -> bool {
    // AppKit's AXUIElementCopyElementAtPosition includes a resizable sibling's
    // outside resize apron (roughly 4 pt; bounded at 8 pt in the model) beyond
    // its Core Graphics frame. Even a child control there describes the sibling,
    // not the exposed target.
    if let Some(other) = super::enclosing_window_id(&element)
        && other != target.window_id
    {
        let sibling = crate::mac::cg::on_screen_window_frame(other)
            .filter(|(pid, _, _)| *pid == target.pid)
            .map(|(_, _, frame)| frame);
        let app = application(target.pid);
        input_timeout(&app);
        return pid_of(&element) == Some(target.pid)
            && agent_screen_model::viewer_press::sibling_apron_title_bar(bounds, sibling, at)
            && input_window(&app, target.window_id).is_some_and(|w| plain_title_bar_at(&w, at));
    }
    let mut saw_tab_group = false;
    let mut saw_toolbar = false;
    for _ in 0..12 {
        input_timeout(&element);
        match string_attribute(&element, "AXRole").as_deref() {
            Some("AXWindow") => {
                return window_id(&element) == Some(target.window_id)
                    && (!saw_tab_group || saw_toolbar)
                    && has_title_bar(&element);
            }
            Some("AXToolbar") => {
                saw_toolbar = true;
            }
            // Empty tab-strip space (`AXTabGroup`) drags the window only when
            // inside `AXToolbar`, so a content `NSTabView` near the top of a
            // window never drags the window (L9).
            Some("AXTabGroup") => {
                saw_tab_group = true;
            }
            Some("AXGroup" | "AXStaticText" | "AXImage" | "AXSplitGroup") => {}
            // A control, text, a list, a web page, or anything unknown:
            // a drag there is the app's.
            _ => return false,
        }
        let Some(parent) = element_attribute(&element, "AXParent") else {
            return false;
        };
        element = parent;
    }
    false
}

const TITLE_BUTTONS: [&str; 4] = [
    "AXCloseButton",
    "AXMinimizeButton",
    "AXZoomButton",
    "AXFullScreenButton",
];

pub(crate) fn in_title_strip(bounds: Rect, at: (f64, f64)) -> bool {
    // Unified toolbars are up to 52 pt tall.
    at.1 - bounds.y <= 52.
}

/// Whether a window has a title bar: one of its buttons. A borderless
/// window, such as a Qt pop-up list or a custom-drawn panel, answers for
/// itself wherever its content has no accessibility element, and its top
/// edge is its first item: a click to wake it there picked that item.
fn has_title_bar(window: &AXUIElement) -> bool {
    TITLE_BUTTONS
        .iter()
        .any(|button| element_attribute(window, button).is_some())
}

fn plain_title_bar_at(window: &AXUIElement, at: (f64, f64)) -> bool {
    let mut has_button = false;
    for name in TITLE_BUTTONS {
        let Ok(button) = try_element_attribute(window, name) else {
            return false;
        };
        if let Some(button) = button {
            input_timeout(&button);
            if frame(&button).is_none_or(|rect| rect.contains(at)) {
                return false;
            }
            has_button = true;
        }
    }
    has_button
        && try_elements_attribute(window, "AXChildren").is_ok_and(|children| {
            children.iter().all(|child| {
                input_timeout(child);
                match string_attribute(child, "AXRole").as_deref() {
                    Some("AXStaticText") => true,
                    Some(_) => frame(child).is_some_and(|rect| !rect.contains(at)),
                    None => false,
                }
            })
        })
}

/// Fit the window inside `bounds` with a 40 pt margin, centered.
/// Minimize a window: what's left when it can't go where it belongs.
pub(crate) fn minimize(target: WindowTarget) -> bool {
    window_element(target).is_some_and(|w| set_minimized(&w, true))
}

/// Whether a window element is minimized to the Dock.
pub(crate) fn is_minimized(window: &AXUIElement) -> bool {
    // SAFETY: `window` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { window.set_messaging_timeout(0.25) };
    attribute(window, "AXMinimized")
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
        .unwrap_or(false)
}

/// The windows Accessibility lists for `pid`, by id, and whether each is
/// minimized. Blocking.
pub(crate) fn windows_minimized(pid: i32) -> Vec<(u32, bool)> {
    elements_attribute(&application(pid), "AXWindows")
        .iter()
        .filter_map(|w| window_id(w).map(|id| (id, is_minimized(w))))
        .collect()
}

/// Minimized state for each window id in `wanted` that Accessibility lists
/// for `pid`, reading `AXWindows` once and querying `AXMinimized` only for
/// the first matching element of each requested id.
pub(crate) fn windows_minimized_for(
    pid: i32,
    wanted: &std::collections::HashSet<u32>,
) -> std::collections::HashMap<u32, bool> {
    if wanted.is_empty() {
        return std::collections::HashMap::new();
    }
    let windows = elements_attribute(&application(pid), "AXWindows");
    collect_minimized_for(&windows, wanted, |w| window_id(w), |w| is_minimized(w))
}

pub(super) fn collect_minimized_for<T>(
    windows: &[T],
    wanted: &std::collections::HashSet<u32>,
    mut get_id: impl FnMut(&T) -> Option<u32>,
    mut read_minimized: impl FnMut(&T) -> bool,
) -> std::collections::HashMap<u32, bool> {
    let mut out = std::collections::HashMap::with_capacity(wanted.len());
    if wanted.is_empty() {
        return out;
    }
    for w in windows {
        if let Some(id) = get_id(w)
            && wanted.contains(&id)
            && !out.contains_key(&id)
        {
            out.insert(id, read_minimized(w));
            if out.len() == wanted.len() {
                break;
            }
        }
    }
    out
}

/// Minimize a window element, or bring it back from the Dock.
pub(crate) fn set_minimized(window: &AXUIElement, minimized: bool) -> bool {
    set_attribute(window, "AXMinimized", CFBoolean::new(minimized))
}

/// Like `set_minimized`, returning `None` if `still_valid()` turns false before
/// or while waiting for the App Turn so no `AXMinimized` write fires past
/// cancellation.
pub(crate) fn set_minimized_if(
    window: &AXUIElement,
    minimized: bool,
    still_valid: impl Fn() -> bool,
) -> Option<bool> {
    set_attribute_if(
        window,
        "AXMinimized",
        CFBoolean::new(minimized),
        still_valid,
    )
}

/// Whether the window shows a sheet, such as one asking whether to save.
pub(crate) fn has_sheet(target: WindowTarget) -> bool {
    window_element(target).is_some_and(|window| {
        elements_attribute(&window, "AXChildren")
            .iter()
            .any(|child| string_attribute(child, "AXRole").as_deref() == Some("AXSheet"))
    })
}

/// The sheets the window shows, or the error when the app didn't answer for
/// the window or one of its children. A window the app doesn't list, as one
/// on another Space, shows none.
pub(crate) fn sheets(target: WindowTarget) -> Result<Vec<Sheet>, AXError> {
    let windows = try_elements_attribute(&application(target.pid), "AXWindows")?;
    let ids: Vec<Option<u32>> = windows.iter().map(|w| window_id(w)).collect();
    let Some(at) = ids.iter().position(|id| *id == Some(target.window_id)) else {
        return if ids.contains(&None) {
            Err(AXError::Failure)
        } else {
            Ok(Vec::new())
        };
    };
    let mut sheets = Vec::new();
    for child in try_elements_attribute(&windows[at], "AXChildren")? {
        if try_string_attribute(&child, "AXRole")?.as_deref() == Some("AXSheet") {
            sheets.push(Sheet {
                on: target.window_id,
                window: window_id(&child),
                frame: frame(&child),
            });
        }
    }
    Ok(sheets)
}

/// Press the window's close button. The app may still keep it open, for
/// example to ask about unsaved changes.
pub(crate) fn close(target: WindowTarget) -> Result<(), MoveError> {
    let window = window_element(target).ok_or(MoveError::NoWindow)?;
    let button = element_attribute(&window, "AXCloseButton").ok_or(MoveError::Rejected)?;
    if perform(&button, "AXPress") {
        Ok(())
    } else {
        Err(MoveError::Rejected)
    }
}

/// The file a window shows, from its `AXDocument` URL, with symlinks resolved.
pub(crate) fn document_path(window: &AXUIElement) -> Option<std::path::PathBuf> {
    string_attribute(window, "AXDocument")
        .and_then(|url| file_url_path(&url))
        .and_then(|p| fs_err::canonicalize(p).ok())
}

#[cfg(test)]
mod tests {
    use super::super::ffi::{error_slot, text_slot};
    use super::*;

    fn slots(
        role: &CFRetained<CFType>,
        subrole: AXError,
        description: AXError,
    ) -> Vec<CFRetained<CFType>> {
        vec![
            role.clone(),
            error_slot(subrole),
            text_slot("Mode"),
            error_slot(description),
            error_slot(AXError::NoValue),
        ]
    }

    #[test]
    fn an_element_whose_app_fails_a_part_of_its_face_still_belongs() {
        let role = text_slot("AXButton");
        let (role, face) = described(&slots(&role, AXError::Failure, AXError::Failure)).unwrap();
        assert_eq!(role, "AXButton");
        let subrole = Some(Face::UNKNOWN.into());
        assert_eq!(face, Ok(Face::new("AXButton", subrole, Some("Mode"), None)));
    }

    #[test]
    fn an_element_without_a_role_is_looked_up_as_unknown() {
        let absent = error_slot(AXError::NoValue);
        let (role, face) = described(&slots(&absent, AXError::NoValue, AXError::NoValue)).unwrap();
        assert_eq!(role, "AXUnknown");
        assert_eq!(face, Ok(Face::new("AXUnknown", None, Some("Mode"), None)));
    }

    #[test]
    fn an_app_that_did_not_answer_vouches_for_no_element() {
        let role = text_slot("AXButton");
        for why in [AXError::CannotComplete, AXError::InvalidUIElement] {
            let (_, face) = described(&slots(&role, why, AXError::NoValue)).unwrap();
            assert_eq!(face, Err(why));
            let unread = error_slot(why);
            let found = described(&slots(&unread, AXError::NoValue, AXError::NoValue));
            assert_eq!(found, Err(why));
        }
    }
}
