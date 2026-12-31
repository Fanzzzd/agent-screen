//! Background click and text-write helpers for classic Win32/WinForms UIA controls
//! whose native UIA patterns would otherwise bring their window to the foreground.

use super::create_automation;
use crate::win::background::{self, Began, Step};
use crate::win::uia::{UiaActionOutcome, UiaError};
use crate::win::windows::WindowError;
use std::cell::Cell;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
};
use windows::core::BOOL;

/// Windows presses and focuses classic controls on their behalf, and brings their window
/// to the user's front to do it.
pub(super) fn raises_its_window(elem: &IUIAutomationElement) -> bool {
    // SAFETY: reads a property of a valid element.
    let framework = unsafe { elem.CurrentFrameworkId() }
        .map_or_else(|_| String::new(), |f| f.display().to_string());
    matches!(framework.as_str(), "Win32" | "WinForm")
}

/// The window an element is, unless another one draws it.
fn own_window(elem: &IUIAutomationElement) -> Option<u64> {
    // SAFETY: reads a property of a valid element.
    let window = unsafe { elem.CurrentNativeWindowHandle() }.ok()?;
    (!window.is_invalid()).then_some(window.0 as usize as u64)
}

/// `elem` and the elements around it, from the inside out.
fn around(
    walker: &IUIAutomationTreeWalker,
    elem: &IUIAutomationElement,
) -> impl Iterator<Item = IUIAutomationElement> {
    std::iter::successors(Some(elem.clone()), |at| {
        // SAFETY: reads the parent of a valid element.
        unsafe { walker.GetParentElement(at) }.ok()
    })
    .take(16)
}

/// Whether `control` shows `elem`, or a part of it, at a point.
fn shows(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    (elem, control): (&IUIAutomationElement, u64),
    (x, y): (i32, i32),
) -> bool {
    // SAFETY: hit-tests a screen point.
    let Ok(top) = (unsafe { uia.ElementFromPoint(POINT { x, y }) }) else {
        return false;
    };
    let same = |a: &IUIAutomationElement| {
        // SAFETY: compares two valid elements.
        unsafe { uia.CompareElements(a, elem) }.is_ok_and(BOOL::as_bool)
    };
    around(walker, &top).find_map(|a| own_window(&a)) == Some(control)
        && around(walker, &top).any(|a| same(&a))
}

/// Press a classic control by clicking it in the background, where nothing covers it.
pub(super) fn click_element(
    hwnd: u64,
    walker: &IUIAutomationTreeWalker,
    elem: &IUIAutomationElement,
    start: impl Fn(Step) -> Result<(), UiaError>,
    began: &Began,
) -> Result<UiaActionOutcome, UiaError> {
    // SAFETY: reads properties of a valid element.
    let (offscreen, bounds) =
        unsafe { (elem.CurrentIsOffscreen(), elem.CurrentBoundingRectangle()) };
    let bounds = bounds.map_err(|e| UiaError::Platform(format!("BoundingRectangle: {e}")))?;
    if offscreen.is_ok_and(BOOL::as_bool) {
        return Err(UiaError::InvalidArgument(
            "the element is scrolled out of view; scroll to it first".into(),
        ));
    }
    let own = own_window(elem);
    let control = around(walker, elem)
        .find_map(|e| own_window(&e))
        .ok_or(UiaError::WindowUnavailable(hwnd))?;
    let uia = create_automation()?;
    let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    let mut result = Err(WindowError::Covered(hwnd));
    for (across, down) in [(2, 2), (1, 2), (3, 2), (2, 1), (2, 3)] {
        let at = (
            bounds.left + width * across / 4,
            bounds.top + height * down / 4,
        );
        let shown = || own.is_some() || shows(&uia, walker, (elem, control), at);
        if !shown() {
            continue;
        }
        let target = (control, own.is_none());
        // The control may show something else there by the time the press goes out.
        let moved = Cell::new(false);
        let start = |step| {
            if step == Step::LetGo {
                return start(step).is_ok();
            }
            if step != Step::Check && !shown() {
                moved.set(true);
            }
            !moved.get() && start(step).is_ok()
        };
        result = background::click_control(hwnd, target, at, &start, began);
        if moved.get() {
            result = Err(WindowError::Covered(hwnd));
        }
        if !matches!(result, Err(WindowError::Covered(_))) {
            break;
        }
    }
    result.map_err(|e| UiaError::Platform(e.to_string()))?;
    Ok(UiaActionOutcome::Done)
}

/// The classic text box that `elem` is or contains, as an editable combo box does.
pub(super) fn text_box(
    elem: &IUIAutomationElement,
    unrestricted: bool,
) -> Result<Option<background::TextBox>, UiaError> {
    own_window(elem).map_or(Ok(None), |control| {
        background::text_box_in(control, unrestricted)
            .map_err(|e| UiaError::Platform(e.to_string()))
    })
}

/// Write into a classic text box, which keeps its undo history and tells its app.
pub(super) fn write_text(
    hwnd: u64,
    control: background::TextBox,
    text: &str,
    replace: bool,
    start: impl Fn(Step) -> Result<(), UiaError>,
) -> Result<UiaActionOutcome, UiaError> {
    background::write_text(hwnd, control, text, replace, &|step| start(step).is_ok())
        .map_err(|e| UiaError::Platform(e.to_string()))?;
    Ok(UiaActionOutcome::Done)
}
