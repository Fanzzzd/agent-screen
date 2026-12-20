use super::Element;
use super::ffi::{
    Budget, application, attribute, element_attribute, elements_attribute, pid_of, set_attribute,
    set_attribute_answer_if, settable, string_attribute, try_element_attribute,
    try_string_attribute, window_id,
};
use super::guarded::{Outcome, write_action};
use super::menus::item_name;
use super::placement::MoveError;
use super::window::{frame, window_element};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::menu_guard::Opener;
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFRetained, CFString, CFType};
use std::ptr::NonNull;

pub(crate) fn perform(element: &AXUIElement, action: &str) -> bool {
    write_action(element, action, || true) == Outcome::Done
}

/// Take the process's App Turn, re-check `allowed`, and perform `action`
/// only if `allowed` still returns `true`. Returns `None` when nothing was
/// sent: the turn was missed or `allowed` said no.
pub(crate) fn perform_if(
    element: &AXUIElement,
    action: &str,
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    write_action(element, action, allowed).succeeded()
}

/// Perform an action, and say whether the element took it. An action that
/// opens a modal often outlasts the messaging timeout and reports
/// `CannotComplete` although it ran, so only an unsupported action counts as
/// not taken: a fallback click then cannot press twice. A missed App Turn
/// sent nothing, so it is not taken either.
pub(crate) fn try_action(element: &AXUIElement, action: &str) -> bool {
    try_action_if(element, action, || true).unwrap_or(false)
}

/// Take the process's App Turn, re-check `allowed`, and try `action` only
/// if `allowed` still returns `true`. Returns `None` when nothing was sent.
pub(crate) fn try_action_if(
    element: &AXUIElement,
    action: &str,
    allowed: impl FnOnce() -> bool,
) -> Option<bool> {
    action_result_if(element, action, allowed).map(|result| result != Action::NotTaken)
}

/// What an app answered to an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Done,
    /// The element doesn't take the action: nothing ran.
    NotTaken,
    /// The app reported an error, as Failure or `CannotComplete`, or answered
    /// late: the action may have run or not.
    Unsure(AXError),
}

/// Take the process's App Turn, re-check `allowed`, and perform `action` only
/// if `allowed` still returns `true`. Returns `None` when nothing was sent.
pub(crate) fn action_result_if(
    element: &AXUIElement,
    action: &str,
    allowed: impl FnOnce() -> bool,
) -> Option<Action> {
    write_action(element, action, allowed).action()
}

/// Make `target` its app's main window, as a click on it would, without
/// the focus event that would end the front app's text input session.
/// Open a URL in this browser window through its address field. Safari
/// opens a URL it is sent in the window it last had active, which a
/// window in the background never becomes. True if the window has an
/// address field Agent Screen knows and took the URL.
pub(crate) fn open_in_address_field(target: WindowTarget, url: &str) -> bool {
    // Safari's.
    const IDS: [&str; 1] = ["WEB_BROWSER_ADDRESS_AND_SEARCH_FIELD"];
    let Some(window) = window_element(target) else {
        return false;
    };
    let mut queue = std::collections::VecDeque::from([(window, 0)]);
    let mut visited = 0;
    while let Some((element, depth)) = queue.pop_front() {
        visited += 1;
        if visited > 400 {
            return false;
        }
        if string_attribute(&element, "AXIdentifier").is_some_and(|id| IDS.contains(&id.as_str())) {
            return set_attribute(&element, "AXValue", &CFString::from_str(url))
                && perform(&element, "AXConfirm");
        }
        if depth < 12 {
            queue.extend(
                elements_attribute(&element, "AXChildren")
                    .into_iter()
                    .map(|c| (c, depth + 1)),
            );
        }
    }
    false
}

/// Any change in the read value counts: a slider's step may be far below
/// `f64::EPSILON`.
#[expect(
    clippy::float_cmp,
    reason = "exact comparison is the rule: an epsilon misses real changes of small values"
)]
pub(super) fn moved(read: f64, before: f64) -> bool {
    read != before
}

/// Substitute a slider value change for a drag only when AX publishes a
/// numeric range, orientation and a thumb position that identifies its
/// direction. After attempting a set, uncertainty is an error, never a
/// reason to issue a second drag through another route.
pub(crate) fn drag_slider(
    target: WindowTarget,
    from: (f64, f64),
    to: (f64, f64),
    allowed: impl Fn() -> bool,
) -> Result<bool, String> {
    use agent_screen_model::substitute::{self, Slider};
    let mut raw: *const AXUIElement = std::ptr::null();
    // SAFETY: `raw` is a live local out-pointer that starts null; AX writes an owned element into it, and the coordinates are plain numbers.
    let result = unsafe {
        application(target.pid).copy_element_at_position(
            crate::num::to_f32(from.0),
            crate::num::to_f32(from.1),
            NonNull::from(&mut raw),
        )
    };
    if result != AXError::Success {
        return Ok(false);
    }
    let Some(raw) = NonNull::new(raw.cast_mut()) else {
        return Ok(false);
    };
    // SAFETY: `raw` is non-null, and AX hands back an owned (+1) reference through the out- pointer, which the `CFRetained` now releases.
    let mut element = unsafe { CFRetained::from_raw(raw) };
    for _ in 0..8 {
        match string_attribute(&element, "AXRole").as_deref() {
            Some("AXSlider") => break,
            Some("AXWindow" | "AXSheet" | "AXApplication" | "AXWebArea") => return Ok(false),
            _ => {}
        }
        let Some(parent) = element_attribute(&element, "AXParent") else {
            return Ok(false);
        };
        element = parent;
    }
    if string_attribute(&element, "AXRole").as_deref() != Some("AXSlider")
        || !settable(&element, "AXValue")
        || element_attribute(&element, "AXWindow").and_then(|window| window_id(&window))
            != Some(target.window_id)
    {
        return Ok(false);
    }
    let number = |name: &str| {
        attribute(&element, name)?
            .downcast_ref::<CFNumber>()?
            .as_f64()
    };
    let (Some(min), Some(max), Some(current), Some(frame)) = (
        number("AXMinValue"),
        number("AXMaxValue"),
        number("AXValue"),
        frame(&element),
    ) else {
        return Ok(false);
    };
    let vertical = match string_attribute(&element, "AXOrientation").as_deref() {
        Some("AXHorizontalOrientation") => false,
        Some("AXVerticalOrientation") => true,
        _ => return Ok(false),
    };
    let slider = Slider {
        frame,
        min,
        max,
        vertical,
    };
    if !frame.contains(from) {
        return Ok(false);
    }
    let Some(value) = substitute::drag_value(slider, from, to, current) else {
        return Ok(false);
    };
    if !allowed() {
        return Err("The slider action stopped before setting its value; its window is no longer available for agent input.".into());
    }
    let confirmed = || {
        number("AXValue").is_some_and(|read| substitute::confirmed(slider, current, value, read))
    };
    if set_attribute(&element, "AXValue", &CFNumber::new_f64(value)) && confirmed() {
        return Ok(true);
    }
    // Chromium reports the write as done and ignores it; its slider moves
    // only by its own step, through AXIncrement and AXDecrement. Each step
    // must show before the next, and must go toward the value.
    let action = if value > current {
        "AXIncrement"
    } else {
        "AXDecrement"
    };
    let mut at = current;
    let mut step = None;
    for _ in 0..substitute::MAX_STEPS {
        if !substitute::step_closer(value, at, step) {
            break;
        }
        if !allowed() {
            return Err("The slider stopped moving partway; its window is no longer available for agent input. Inspect its current value before retrying.".into());
        }
        if !perform(&element, action) {
            break;
        }
        let mut read = number("AXValue");
        for _ in 0..60 {
            if read.is_some_and(|read| moved(read, at)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            read = number("AXValue");
        }
        match read {
            Some(read) if moved(read, at) && (read - at).signum() == (value - at).signum() => {
                step = Some((read - at).abs());
                at = read;
            }
            _ => break,
        }
    }
    if confirmed() {
        Ok(true)
    } else {
        Err("The slider's accessibility value change was not confirmed. Inspect its current value before retrying; no fallback drag was sent.".into())
    }
}

/// Like `with_moves_direct`, re-checking `still_valid()` before disabling
/// `AXEnhancedUserInterface` (including inside the App Turn acquisition) so
/// an ended display or Takeover never writes `AXEnhancedUserInterface` after
/// cancellation. Restores `AXEnhancedUserInterface` only when this call
/// actually cleared it.
pub(super) fn with_moves_direct_if<T>(
    window: &AXUIElement,
    timeout_secs: Option<f32>,
    still_valid: &dyn Fn() -> bool,
    f: impl FnOnce() -> Result<T, MoveError>,
) -> Result<T, MoveError> {
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    // Every Accessibility move counts as one for the claims' self-heal.
    let _moving = window_id(window).map(crate::mac::claims::moving);
    let mut pid = 0;
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
    let app = (unsafe { window.pid(NonNull::from(&mut pid)) } == AXError::Success).then(|| {
        let app = application(pid);
        if let Some(timeout) = timeout_secs {
            // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
            unsafe { app.set_messaging_timeout(timeout) };
        }
        app
    });
    let enhanced = app.as_ref().is_some_and(|app| {
        attribute(app, "AXEnhancedUserInterface")
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
            == Some(true)
    });
    let mut cleared = false;
    if let (true, Some(app)) = (enhanced, app.as_ref()) {
        let Some(ans) = set_attribute_answer_if(
            app,
            "AXEnhancedUserInterface",
            CFBoolean::new(false),
            still_valid,
        ) else {
            return Err(MoveError::Cancelled);
        };
        cleared = ans == AXError::Success;
    }
    let result = f();
    if cleared && let Some(app) = app.as_ref() {
        set_attribute(app, "AXEnhancedUserInterface", CFBoolean::new(true));
    }
    result
}

/// While `VoiceOver`'s `AXEnhancedUserInterface` is on, Chromium animates
/// window moves and resizes, slowly. Turn it off around a move. The window
/// counts as moving meanwhile (`claims::moving`), as with
/// `with_moves_direct_if`: every Accessibility move comes through these two.
pub(super) fn with_moves_direct<T>(
    window: &AXUIElement,
    timeout_secs: Option<f32>,
    f: impl FnOnce() -> T,
) -> T {
    let _moving = window_id(window).map(crate::mac::claims::moving);
    let mut pid = 0;
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
    let app = (unsafe { window.pid(NonNull::from(&mut pid)) } == AXError::Success).then(|| {
        let app = application(pid);
        if let Some(timeout) = timeout_secs {
            // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
            unsafe { app.set_messaging_timeout(timeout) };
        }
        app
    });
    let enhanced = app.as_ref().is_some_and(|app| {
        attribute(app, "AXEnhancedUserInterface")
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
            == Some(true)
    });
    if let (true, Some(app)) = (enhanced, app.as_ref()) {
        set_attribute(app, "AXEnhancedUserInterface", CFBoolean::new(false));
    }
    let result = f();
    if let (true, Some(app)) = (enhanced, app.as_ref()) {
        set_attribute(app, "AXEnhancedUserInterface", CFBoolean::new(true));
    }
    result
}

/// The element at a global point of app `pid`, as a click there would hit
/// it: the deepest one accessibility knows.
pub(crate) fn element_at(pid: i32, at: (f64, f64)) -> Option<Element> {
    element_at_in(&application(pid), at)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorHint {
    Text,
    Link,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CursorRegion {
    pub shape: CursorHint,
    pub bounds: Option<Rect>,
}

pub(crate) enum PointerHit {
    Control(Option<CursorRegion>),
    Other(Option<Element>),
}

/// The cursor and the drag owner must refer to the same hit test.
pub(crate) fn pointer_hit(pid: i32, at: (f64, f64)) -> Result<PointerHit, AXError> {
    use super::ffi::{CURSOR_NAMES, CURSOR_NAMES_ARRAY, multiple_values_result};
    let budget = Budget(std::time::Instant::now() + std::time::Duration::from_millis(20));
    let arm = |element: &AXUIElement| {
        budget
            .arm(element)
            .then_some(())
            .ok_or(AXError::CannotComplete)
    };
    let app = application(pid);
    arm(&app)?;
    let leaf = try_element_at_in(&app, at)?;
    let mut current = leaf.clone();
    for depth in 0..3 {
        let Some(element) = current else { break };
        arm(&element)?;
        let values = multiple_values_result(&element, &CURSOR_NAMES, &CURSOR_NAMES_ARRAY)?;
        let role = values[0]
            .downcast_ref::<CFString>()
            .ok_or(AXError::CannotComplete)?;
        let shape = match role.to_string().as_str() {
            "AXTextArea" | "AXTextField" | "AXSearchField" => CursorHint::Text,
            "AXLink" => CursorHint::Link,
            "AXButton" | "AXPopUpButton" | "AXMenuButton" | "AXComboBox" | "AXSlider"
            | "AXScrollBar" | "AXRow" | "AXCell" | "AXRadioButton" | "AXCheckBox"
            | "AXSplitter" => return Ok(PointerHit::Control(None)),
            "AXStaticText" | "AXGroup" | "AXImage" if depth < 2 => {
                arm(&element)?;
                current = try_element_attribute(&element, "AXParent")?;
                continue;
            }
            _ => break,
        };
        let bounds =
            super::window::frame_from(&values[1], &values[2]).filter(|rect| rect.contains(at));
        return Ok(PointerHit::Control(Some(CursorRegion { shape, bounds })));
    }
    Ok(PointerHit::Other(leaf))
}

/// A quick role check for a posted click. A slow app must not delay
/// every click for the usual accessibility timeout. Use fresh elements
/// so these short timeouts don't affect a later action. A hit test or
/// role read that fails or runs out of time is `Unknown`, not a control
/// that opens no menu.
pub(crate) fn menu_opener_at(pid: i32, at: (f64, f64)) -> Opener {
    let budget = Budget(std::time::Instant::now() + std::time::Duration::from_millis(15));
    let app = application(pid);
    if !budget.arm(&app) {
        return Opener::Unknown;
    }
    let element = match try_element_at_in(&app, at) {
        Ok(Some(element)) => element,
        Ok(None) => return Opener::NotMenu,
        Err(_) => return Opener::Unknown,
    };
    if !budget.arm(&element) {
        return Opener::Unknown;
    }
    match try_string_attribute(&element, "AXRole") {
        Ok(role)
            if role
                .as_deref()
                .is_some_and(agent_screen_model::shared_app::may_open_menu) =>
        {
            Opener::Menu
        }
        Ok(_) => Opener::NotMenu,
        Err(_) => Opener::Unknown,
    }
}

/// The element at a global point of `app`, an application element.
pub(super) fn element_at_in(app: &AXUIElement, at: (f64, f64)) -> Option<Element> {
    try_element_at_in(app, at).ok().flatten()
}

/// Keep a failed hit test distinct from a point with no element. A
/// timeout can't establish that a menu has gone.
pub(super) fn try_element_at_in(
    app: &AXUIElement,
    at: (f64, f64),
) -> Result<Option<Element>, AXError> {
    let mut raw: *const AXUIElement = std::ptr::null();
    // SAFETY: the out pointer is writable and remains valid through the call.
    let error = unsafe {
        app.copy_element_at_position(
            crate::num::to_f32(at.0),
            crate::num::to_f32(at.1),
            NonNull::from(&mut raw),
        )
    };
    // SAFETY: a non-null Copy result transfers one retain to the caller.
    let element = NonNull::new(raw.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) });
    match error {
        AXError::Success => Ok(element),
        AXError::NoValue => Ok(None),
        _ => Err(error),
    }
}

/// What accessibility says is at a global point of app `pid`, for a real
/// click to check that it still aims at the same thing (ADR 0013,
/// "Clicks"): the hit element's role, subrole, title and description and
/// the name of its row, cell or link, each None when the app didn't
/// answer for it, and the frame of that row, cell or link, or else of the
/// element, in global points, when `framed` asks for it. Every read
/// together takes at most `budget`: an app that stalls past it leaves both
/// unknown, and the pixels decide.
pub(crate) fn target_at(
    pid: i32,
    at: (f64, f64),
    budget: std::time::Duration,
    framed: bool,
) -> (
    Option<agent_screen_model::real_click::Identity>,
    Option<Rect>,
) {
    let started = std::time::Instant::now();
    let budget = Budget(started + budget);
    // SAFETY: `AXUIElementCreateApplication` accepts any pid and returns an owned element without messaging the app.
    let app = unsafe { AXUIElement::new_application(pid) };
    let Some(element) = budget.arm(&app).then(|| element_at_in(&app, at)).flatten() else {
        return (None, None);
    };
    let read = |e: &AXUIElement, name| budget.arm(e).then(|| string_attribute(e, name)).flatten();
    // A list's row, a table's cell or a web row's link frames and names
    // what a reorder would change.
    let mut item = None;
    let mut next = Some(element.clone());
    for _ in 0..6 {
        let Some(e) = next else { break };
        if matches!(
            read(&e, "AXRole").as_deref(),
            Some("AXRow" | "AXCell" | "AXLink")
        ) {
            item = Some(e);
            break;
        }
        next = budget
            .arm(&e)
            .then(|| element_attribute(&e, "AXParent"))
            .flatten();
    }
    let name = item.as_deref().and_then(|i| item_name(i, &budget));
    let identity = agent_screen_model::real_click::element_identity([
        read(&element, "AXRole"),
        read(&element, "AXSubrole"),
        read(&element, "AXTitle"),
        read(&element, "AXDescription"),
        name,
    ]);
    let framed = framed
        .then(|| {
            item.as_deref()
                .filter(|i| budget.arm(i))
                .and_then(frame)
                .or_else(|| budget.arm(&element).then(|| frame(&element)).flatten())
        })
        .flatten();
    let took = started.elapsed().as_millis();
    if budget.over() {
        tracing::info!(
            "input queue: accessibility at the click took {took} ms, past its budget; the pixels decide"
        );
        return (None, None);
    }
    tracing::info!("input queue: accessibility at the click read in {took} ms: {identity:?}");
    (identity, framed)
}

/// The actions an element takes, such as `AXPress` and `AXConfirm`.
pub(crate) fn actions(element: &AXUIElement) -> Vec<String> {
    let mut raw: *const CFArray = std::ptr::null();
    // SAFETY: `raw` is a live local out-pointer that starts null; AX writes an owned CFArray into it.
    let error = unsafe { element.copy_action_names(NonNull::from(&mut raw)) };
    let Some(raw) = NonNull::new(raw.cast_mut()) else {
        return Vec::new();
    };
    // SAFETY: `raw` is non-null, and AX hands back an owned (+1) reference through the out- pointer, which the `CFRetained` now releases.
    let array = unsafe { CFRetained::from_raw(raw) };
    if error != AXError::Success {
        return Vec::new();
    }
    // SAFETY: `CFArray<T>` is a typed view of the same object for every `T`, and AX array
    // attributes hold CFTypes; the view lives no longer than the array it borrows.
    let array: &CFArray<CFType> = unsafe { &*(&raw const *array).cast::<CFArray<CFType>>() };
    array
        .to_vec()
        .into_iter()
        .filter_map(|v| v.downcast_ref::<CFString>().map(ToString::to_string))
        .collect()
}

/// Whatever is on screen at a global point, any app's or the system's.
pub(crate) fn on_screen_at(at: (f64, f64)) -> Option<(i32, Element)> {
    let mut raw: *const AXUIElement = std::ptr::null();
    // SAFETY: `AXUIElementCreateSystemWide` takes no arguments and returns an owned element.
    let system = unsafe { AXUIElement::new_system_wide() };
    // SAFETY: `raw` is a live local out-pointer that starts null; AX writes an owned element into it, and the coordinates are plain numbers.
    let error = unsafe {
        system.copy_element_at_position(
            crate::num::to_f32(at.0),
            crate::num::to_f32(at.1),
            NonNull::from(&mut raw),
        )
    };
    let raw = NonNull::new(raw.cast_mut())?;
    // SAFETY: `raw` is non-null, and AX hands back an owned (+1) reference through the out- pointer, which the `CFRetained` now releases.
    let element = unsafe { CFRetained::from_raw(raw) };
    if error != AXError::Success {
        return None;
    }
    Some((pid_of(&element)?, element))
}
