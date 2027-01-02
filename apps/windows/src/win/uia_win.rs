use super::{
    ACTION_TIMEOUT, Start, UiaAction, UiaActionOutcome, UiaError, UiaNode, UiaPatterns,
    UiaRuntimeId, UiaTreeRead, UiaWalkStep, classify_uia_hresult, extended, hides_overflow,
};
use crate::win::background::{self, Began, Step};
use crate::win::ccd::ScreenRect;
use agent_screen_model::tree::{MAX_DEPTH, MAX_VISITS, TruncationReasons};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK};

#[path = "uia_win/cached.rs"]
mod cached;
#[cfg(test)]
#[path = "uia_win/cached_tests.rs"]
mod cached_tests;
#[path = "uia_win/classic.rs"]
mod classic;
#[path = "uia_win/live.rs"]
mod live;
#[cfg(test)]
#[path = "uia_win/live_tests.rs"]
mod live_tests;
use cached::WholeView;
use classic::{click_element, raises_its_window, text_box, write_text};
use live::ask_chromium;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Expanded, ExpandCollapseState_PartiallyExpanded,
    IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationRangeValuePattern, IUIAutomationScrollItemPattern,
    IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern, IUIAutomationTextPattern,
    IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_RangeValuePatternId,
    UIA_ScrollItemPatternId, UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_TextPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BOOL, BSTR};

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, UiaError> {
        crate::win::capture::pin_process_mta()
            .map_err(|err| UiaError::Platform(format!("CoIncrementMTAUsage failed: {err}")))?;
        // SAFETY: initializing COM MTA for the current worker call.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread is already COM-initialized in STA; UIA works and we must not uninit.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(UiaError::Platform(format!("CoInitializeEx failed: {hr:?}")))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: balances a successful `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn create_automation() -> Result<IUIAutomation, UiaError> {
    // SAFETY: creating the standard system `CUIAutomation` COM object.
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| UiaError::Platform(format!("CoCreateInstance(CUIAutomation): {e}")))
}

fn hwnd_from_u64(hwnd: u64) -> Result<HWND, UiaError> {
    let raw = usize::try_from(hwnd).map_err(|_| UiaError::WindowUnavailable(hwnd))?;
    Ok(HWND(raw as *mut c_void))
}

fn runtime_id_of(elem: &IUIAutomationElement) -> UiaRuntimeId {
    // SAFETY: `GetRuntimeId` returns a COM-allocated 1D `SAFEARRAY` of `i32`.
    let Ok(psa) = (unsafe { elem.GetRuntimeId() }) else {
        return Vec::new();
    };
    if psa.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // SAFETY: querying 1D bounds and reading elements before destroying the SAFEARRAY.
    unsafe {
        if let (Ok(lb), Ok(ub)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1))
            && ub >= lb
        {
            let mut data_ptr: *mut c_void = std::ptr::null_mut();
            if SafeArrayAccessData(psa, &raw mut data_ptr).is_ok() && !data_ptr.is_null() {
                let count = usize::try_from(ub - lb + 1).unwrap_or(0);
                let slice = std::slice::from_raw_parts(data_ptr.cast::<i32>(), count);
                out.extend_from_slice(slice);
                drop(SafeArrayUnaccessData(psa));
            }
        }
        drop(SafeArrayDestroy(psa));
    }
    out
}

fn read_node_patterns(
    elem: &IUIAutomationElement,
    value_pat: Option<&IUIAutomationValuePattern>,
    sel_pat: Option<&IUIAutomationSelectionItemPattern>,
) -> UiaPatterns {
    // SAFETY: UIA COM pattern queries on a valid `IUIAutomationElement`.
    unsafe {
        let value_read_only =
            value_pat.is_some_and(|p| p.CurrentIsReadOnly().is_ok_and(BOOL::as_bool));
        UiaPatterns {
            invoke: elem
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .is_ok(),
            toggle: elem
                .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .is_ok(),
            selection_item: sel_pat.is_some(),
            expand_collapse: elem
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
                .is_ok(),
            value: value_pat.is_some(),
            value_read_only,
            scroll_item: elem
                .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                .is_ok(),
            range_value: elem
                .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                .is_ok(),
            text: elem
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .is_ok(),
        }
    }
}

/// `windows-core` maps a NULL COM out-pointer with `S_OK`/`S_FALSE` (`is_ok()`)
/// to `Err(Error::empty())` (`code() == HRESULT(0)` -> `UiaWalkStep::End`),
/// while failed COM HRESULTs have `code().is_err()` (`< 0` -> `UiaWalkStep::Error`).
fn classify_step<T>(res: windows::core::Result<T>) -> UiaWalkStep<T> {
    classify_uia_hresult(res.map_err(|err| err.code().0))
}

/// How much of a window to read, and why some of it is missing.
#[derive(Default)]
struct VisitBudget {
    visited: usize,
    truncation: TruncationReasons,
}

impl VisitBudget {
    const fn visit(&mut self) {
        self.visited = self.visited.saturating_add(1);
    }

    /// Some of the tree did not answer.
    fn missed(&mut self) {
        self.truncation |= TruncationReasons::PARTIAL_READ;
    }

    /// Whether to read one more child, one there is, of an element at `depth`.
    fn allows(&mut self, depth: usize) -> bool {
        if depth >= MAX_DEPTH {
            self.truncation |= TruncationReasons::DEPTH_CAP;
        } else if self.visited >= MAX_VISITS {
            self.truncation |= TruncationReasons::NODE_CAP;
        } else {
            return true;
        }
        false
    }
}

fn read_node_children(
    walker: &IUIAutomationTreeWalker,
    whole: &mut WholeView,
    elem: &IUIAutomationElement,
    depth: usize,
    budget: &mut VisitBudget,
) -> Vec<UiaNode> {
    let mut children = Vec::new();
    // SAFETY: walking direct control-view children.
    let mut step = classify_step(unsafe { walker.GetFirstChildElement(elem) });
    loop {
        match step {
            UiaWalkStep::Element(child) => {
                if !budget.allows(depth) {
                    break;
                }
                children.push(read_node_recursive(
                    walker,
                    whole,
                    &child,
                    depth + 1,
                    budget,
                ));
                // SAFETY: advancing to next sibling in control view.
                step = classify_step(unsafe { walker.GetNextSiblingElement(&child) });
            }
            UiaWalkStep::End => break,
            UiaWalkStep::Error => {
                budget.missed();
                break;
            }
        }
    }
    children
}

/// The value of an element, unless it is a password field.
fn read_value(pattern: Option<&IUIAutomationValuePattern>, is_password: bool) -> Option<String> {
    let pattern = pattern.filter(|_| !is_password)?;
    // SAFETY: reads a property of a valid pattern.
    let value = unsafe { pattern.CurrentValue() }.ok()?;
    Some(value.display().to_string())
}

fn read_node_recursive(
    walker: &IUIAutomationTreeWalker,
    whole: &mut WholeView,
    elem: &IUIAutomationElement,
    depth: usize,
    budget: &mut VisitBudget,
) -> UiaNode {
    if let Some(whole) = whole.of(elem) {
        return cached::node(&whole, depth, budget);
    }
    budget.visit();
    // SAFETY: UIA COM property getters on a valid `IUIAutomationElement`.
    let (
        runtime_id,
        control_type,
        name,
        bounds,
        enabled,
        focused,
        is_password,
        value,
        selected,
        patterns,
    ) = unsafe {
        let runtime_id = runtime_id_of(elem);
        let control_type = elem.CurrentControlType().map_or(0, |c| c.0);
        let name = elem
            .CurrentName()
            .map_or_else(|_| String::new(), |b| b.display().to_string());
        let bounds = bounds_of(elem);
        let enabled = elem.CurrentIsEnabled().is_ok_and(BOOL::as_bool);
        let focused = elem.CurrentHasKeyboardFocus().is_ok_and(BOOL::as_bool);
        // Fail closed: if UIA cannot report `IsPassword`, treat the control as a password field.
        let is_password = elem.CurrentIsPassword().map(BOOL::as_bool).unwrap_or(true);

        let value_pat = elem
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok();
        let value = read_value(value_pat.as_ref(), is_password);

        let sel_pat = elem
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .ok();
        let selected = sel_pat
            .as_ref()
            .and_then(|p| p.CurrentIsSelected().ok().map(BOOL::as_bool));
        let patterns = read_node_patterns(elem, value_pat.as_ref(), sel_pat.as_ref());

        (
            runtime_id,
            control_type,
            name,
            bounds,
            enabled,
            focused,
            is_password,
            value,
            selected,
            patterns,
        )
    };

    let children = read_node_children(walker, whole, elem, depth, budget);

    UiaNode {
        runtime_id,
        control_type,
        name,
        value,
        bounds,
        enabled,
        focused,
        is_password,
        selected,
        patterns,
        children,
    }
}

pub(super) fn read_window_uia_tree(hwnd: u64) -> Result<UiaTreeRead, UiaError> {
    read_tree(hwnd, WholeView::new)
}

fn read_tree(
    hwnd: u64,
    whole: impl FnOnce(&IUIAutomation) -> WholeView,
) -> Result<UiaTreeRead, UiaError> {
    let _com = ComGuard::init_mta()?;
    let uia = create_automation()?;
    let raw_hwnd = hwnd_from_u64(hwnd)?;
    // SAFETY: `ElementFromHandle` resolves the top-level window's root UIA element.
    let root = unsafe { uia.ElementFromHandle(raw_hwnd) }
        .map_err(|_| UiaError::WindowUnavailable(hwnd))?;
    // SAFETY: `ControlViewWalker` returns the COM control-view tree walker.
    let walker = unsafe { uia.ControlViewWalker() }
        .map_err(|e| UiaError::Platform(format!("ControlViewWalker: {e}")))?;
    let mut budget = VisitBudget::default();
    let root = read_node_recursive(&walker, &mut whole(&uia), &root, 0, &mut budget);
    Ok(UiaTreeRead {
        root,
        truncation: budget.truncation,
    })
}

fn find_live_element(
    walker: &IUIAutomationTreeWalker,
    root: &IUIAutomationElement,
    target_id: &[i32],
) -> Option<IUIAutomationElement> {
    let mut stack = vec![root.clone()];
    let mut visited = 0usize;
    while let Some(elem) = stack.pop() {
        if visited >= MAX_VISITS {
            break;
        }
        visited += 1;
        if runtime_id_of(&elem) == target_id {
            return Some(elem);
        }
        // SAFETY: enumerating control-view children.
        let mut child_opt = unsafe { walker.GetFirstChildElement(&elem) }.ok();
        let mut children = Vec::new();
        while let Some(child) = child_opt {
            // SAFETY: advancing to next sibling in control view.
            child_opt = unsafe { walker.GetNextSiblingElement(&child) }.ok();
            children.push(child);
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

pub(super) fn perform_uia_action(
    hwnd: u64,
    runtime_id: &[i32],
    action: &UiaAction,
    unrestricted: bool,
    start: Start<'_>,
    began: &Began,
) -> Result<UiaActionOutcome, UiaError> {
    let _com = ComGuard::init_mta()?;
    let uia = create_automation()?;
    let raw_hwnd = hwnd_from_u64(hwnd)?;
    // SAFETY: `ElementFromHandle` resolves the top-level window's root UIA element.
    let root = unsafe { uia.ElementFromHandle(raw_hwnd) }
        .map_err(|_| UiaError::WindowUnavailable(hwnd))?;
    // SAFETY: `ControlViewWalker` returns the COM control-view tree walker.
    let walker = unsafe { uia.ControlViewWalker() }
        .map_err(|e| UiaError::Platform(format!("ControlViewWalker: {e}")))?;
    if runtime_id.is_empty() {
        return Err(UiaError::ElementStale(0));
    }
    let elem = ask_chromium(&uia, raw_hwnd, &root, runtime_id)
        .or_else(|| find_live_element(&walker, &root, runtime_id))
        .ok_or(UiaError::ElementStale(0))?;

    let guards_text = !unrestricted
        && matches!(
            action,
            UiaAction::SetValue(_) | UiaAction::InsertText(_) | UiaAction::ReadText
        );
    let leaves_passwords = || {
        // SAFETY: querying `CurrentIsPassword` on a valid COM `IUIAutomationElement`.
        // Fail closed when the property cannot be read.
        if guards_text && unsafe { elem.CurrentIsPassword() }.map_or(true, BOOL::as_bool) {
            return Err(UiaError::PasswordProtected);
        }
        Ok(())
    };
    leaves_passwords()?;

    let front = (!matches!(action, UiaAction::ReadText | UiaAction::Locate))
        .then(|| background::UserFront::guard(hwnd, Some(ACTION_TIMEOUT)))
        .transpose()
        .map_err(|refused| UiaError::Platform(refused.to_string()))?;
    let click = RefCell::new(None);
    let ask = |step| {
        if matches!(step, Step::Write | Step::LetGo) {
            return start(step, None);
        }
        // The app may have made it a password field meanwhile.
        leaves_passwords()?;
        // SAFETY: reads properties of a valid element.
        let (role, name) = unsafe { (elem.CurrentControlType(), elem.CurrentName()) };
        let role = role.map_err(|_| UiaError::ElementStale(0))?.0;
        let name = name
            .map_err(|_| UiaError::ElementStale(0))?
            .display()
            .to_string();
        start(step, Some((role, &name)))
    };
    // What passes the question on tells only whether it was refused.
    let refused = Cell::new(None);
    // Reads can hang too, so each action asks right before it changes something.
    let start = |step| {
        ask(step).map_err(|why| {
            let told = UiaError::Platform(why.to_string());
            refused.set(Some(why));
            told
        })?;
        if let Some(front) = &front {
            match step {
                Step::Press(_) => {
                    front.limit(Some(ACTION_TIMEOUT * 2));
                    click.borrow_mut().get_or_insert_with(|| front.click());
                }
                Step::LetGo => {
                    click.take();
                    front.limit(Some(ACTION_TIMEOUT));
                }
                Step::Check | Step::Act | Step::Write => {}
            }
        }
        Ok(())
    };
    // SAFETY: reads a property of a valid element.
    let app = unsafe { elem.CurrentProcessId() };
    if let (Some(front), Ok(app)) = (&front, app) {
        front.reaches(app.cast_unsigned());
    }
    // SAFETY: executing UIA pattern calls on the validated live COM element.
    let done = unsafe {
        let how = (action, unrestricted);
        execute_pattern(hwnd, &walker, &elem, how, start, began)
    };
    done.map_err(|why| refused.take().unwrap_or(why))
}

unsafe fn execute_press(
    hwnd: u64,
    walker: &IUIAutomationTreeWalker,
    elem: &IUIAutomationElement,
    start: impl Fn(Step) -> Result<(), UiaError>,
    began: &Began,
) -> Result<UiaActionOutcome, UiaError> {
    // SAFETY: querying and invoking COM UIA patterns on a valid `IUIAutomationElement`.
    unsafe {
        if let Ok(inv) = elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        {
            if raises_its_window(elem) {
                return click_element(hwnd, walker, elem, start, began);
            }
            start(Step::Act)?;
            inv.Invoke()
                .map_err(|e| UiaError::Platform(format!("Invoke: {e}")))?;
            return Ok(UiaActionOutcome::Done);
        }
        if let Ok(tog) = elem.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        {
            if raises_its_window(elem) {
                return click_element(hwnd, walker, elem, start, began);
            }
            start(Step::Act)?;
            tog.Toggle()
                .map_err(|e| UiaError::Platform(format!("Toggle: {e}")))?;
            return Ok(UiaActionOutcome::Done);
        }
        if let Ok(sel) = elem
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        {
            start(Step::Act)?;
            sel.Select()
                .map_err(|e| UiaError::Platform(format!("Select: {e}")))?;
            return Ok(UiaActionOutcome::Done);
        }
        if let Ok(ec) = elem
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
        {
            let state = ec.CurrentExpandCollapseState();
            start(Step::Act)?;
            let res = if state == Ok(ExpandCollapseState_Expanded)
                || state == Ok(ExpandCollapseState_PartiallyExpanded)
            {
                ec.Collapse()
            } else {
                ec.Expand()
            };
            res.map_err(|e| UiaError::Platform(format!("ExpandCollapse: {e}")))?;
            return Ok(UiaActionOutcome::Done);
        }
    }
    Err(UiaError::UnsupportedAction(
        "element exposes no Invoke, Toggle, SelectionItem, or ExpandCollapse pattern".into(),
    ))
}

/// The element's place on the screen, if it has any.
unsafe fn bounds_of(elem: &IUIAutomationElement) -> Option<ScreenRect> {
    // SAFETY: a property read on a valid COM `IUIAutomationElement`.
    rect_of(unsafe { elem.CurrentBoundingRectangle() }.ok()?)
}

fn rect_of(r: RECT) -> Option<ScreenRect> {
    let w = u32::try_from(r.right.saturating_sub(r.left)).ok()?;
    let h = u32::try_from(r.bottom.saturating_sub(r.top)).ok()?;
    (w > 0 && h > 0).then(|| ScreenRect::new(r.left, r.top, w, h))
}

/// The bounds of every ancestor that shows its children only inside them.
fn bounds_around(elem: &IUIAutomationElement) -> Result<Vec<ScreenRect>, UiaError> {
    let uia = create_automation()?;
    // SAFETY: walking the control view up from a valid element.
    unsafe {
        let walker = uia
            .ControlViewWalker()
            .map_err(|e| UiaError::Platform(format!("ControlViewWalker: {e}")))?;
        let mut around = Vec::new();
        let mut next = walker.GetParentElement(elem).ok();
        for _ in 0..MAX_DEPTH {
            let Some(parent) = next else { break };
            let scrolls = parent
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .is_ok();
            if scrolls
                || parent
                    .CurrentControlType()
                    .is_ok_and(|t| hides_overflow(t.0))
            {
                around.extend(bounds_of(&parent));
            }
            next = walker.GetParentElement(&parent).ok();
        }
        Ok(around)
    }
}

unsafe fn execute_read_text(elem: &IUIAutomationElement) -> UiaActionOutcome {
    // SAFETY: querying read-only COM ValuePattern and TextPattern on a valid element.
    unsafe {
        let value_text = elem
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .and_then(|p| p.CurrentValue().ok().map(|b| b.display().to_string()));
        let text_pat = elem
            .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            .ok();
        let doc_text = value_text.or_else(|| {
            text_pat.as_ref().and_then(|p| {
                p.DocumentRange()
                    .ok()
                    .and_then(|r| r.GetText(-1).ok().map(|b| b.display().to_string()))
            })
        });
        let selected = text_pat.as_ref().and_then(|p| {
            let ranges = p.GetSelection().ok()?;
            let len = ranges.Length().ok()?;
            if len <= 0 {
                return None;
            }
            ranges
                .GetElement(0)
                .ok()
                .and_then(|r| r.GetText(-1).ok().map(|b| b.display().to_string()))
                .filter(|s| !s.is_empty())
        });
        UiaActionOutcome::ReadText {
            text: doc_text,
            selected,
        }
    }
}

unsafe fn execute_pattern(
    hwnd: u64,
    walker: &IUIAutomationTreeWalker,
    elem: &IUIAutomationElement,
    (action, unrestricted): (&UiaAction, bool),
    start: impl Fn(Step) -> Result<(), UiaError>,
    began: &Began,
) -> Result<UiaActionOutcome, UiaError> {
    // SAFETY: all COM pattern calls below operate on the caller's validated `IUIAutomationElement`.
    unsafe {
        match action {
            UiaAction::Press => execute_press(hwnd, walker, elem, start, began),
            UiaAction::ShowMenu => {
                if let Ok(ec) = elem.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                ) {
                    start(Step::Act)?;
                    ec.Expand()
                        .map_err(|e| UiaError::Platform(format!("Expand: {e}")))?;
                    return Ok(UiaActionOutcome::Done);
                }
                Err(UiaError::UnsupportedAction(
                    "element exposes no ExpandCollapse pattern for show_menu".into(),
                ))
            }
            UiaAction::Focus => {
                let control = elem.CurrentNativeWindowHandle().unwrap_or_default();
                if control.is_invalid() {
                    return Err(UiaError::UnsupportedAction(
                        "focus would bring this window to the user's front; click the element instead".into(),
                    ));
                }
                background::focus_control(hwnd, control.0 as usize as u64, &|step| {
                    start(step).is_ok()
                })
                .map_err(|e| UiaError::Platform(e.to_string()))?;
                Ok(UiaActionOutcome::Done)
            }
            UiaAction::SetValue(text) => {
                let pat = elem
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .map_err(|_| {
                        UiaError::UnsupportedAction("element exposes no ValuePattern".into())
                    })?;
                if pat.CurrentIsReadOnly().is_ok_and(BOOL::as_bool) {
                    return Err(UiaError::UnsupportedAction(
                        "element value is read-only".into(),
                    ));
                }
                if raises_its_window(elem)
                    && let Some(control) = text_box(elem, unrestricted)?
                {
                    return write_text(hwnd, control, text, true, start);
                }
                start(Step::Act)?;
                pat.SetValue(&BSTR::from(text.as_str()))
                    .map_err(|e| UiaError::Platform(format!("SetValue: {e}")))?;
                Ok(UiaActionOutcome::Done)
            }
            UiaAction::InsertText(text) => {
                let pat = elem
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .map_err(|_| {
                        UiaError::UnsupportedAction("element exposes no ValuePattern".into())
                    })?;
                if pat.CurrentIsReadOnly().is_ok_and(BOOL::as_bool) {
                    return Err(UiaError::UnsupportedAction(
                        "element value is read-only".into(),
                    ));
                }
                if raises_its_window(elem)
                    && let Some(control) = text_box(elem, unrestricted)?
                {
                    return write_text(hwnd, control, text, false, start);
                }
                let all = extended(text, start, || {
                    pat.CurrentValue()
                        .map(|held| held.display().to_string())
                        .map_err(|e| UiaError::Platform(format!("CurrentValue: {e}")))
                })?;
                pat.SetValue(&BSTR::from(all.as_str()))
                    .map_err(|e| UiaError::Platform(format!("SetValue(insert): {e}")))?;
                Ok(UiaActionOutcome::Done)
            }
            UiaAction::Locate => {
                start(Step::Check)?;
                Ok(UiaActionOutcome::Located {
                    bounds: bounds_of(elem),
                    around: bounds_around(elem)?,
                })
            }
            UiaAction::ReadText => {
                start(Step::Check)?;
                Ok(execute_read_text(elem))
            }
            UiaAction::ScrollIntoView => {
                let pat = elem
                    .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                    .map_err(|_| {
                        UiaError::UnsupportedAction("element exposes no ScrollItemPattern".into())
                    })?;
                start(Step::Act)?;
                pat.ScrollIntoView()
                    .map_err(|e| UiaError::Platform(format!("ScrollIntoView: {e}")))?;
                Ok(UiaActionOutcome::Done)
            }
            UiaAction::Increment => execute_range_step(elem, true, start),
            UiaAction::Decrement => execute_range_step(elem, false, start),
        }
    }
}

unsafe fn execute_range_step(
    elem: &IUIAutomationElement,
    increment: bool,
    start: impl Fn(Step) -> Result<(), UiaError>,
) -> Result<UiaActionOutcome, UiaError> {
    // SAFETY: querying and updating COM RangeValuePattern on the caller's validated element.
    unsafe {
        let pat = elem
            .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
            .map_err(|_| {
                UiaError::UnsupportedAction("element exposes no RangeValuePattern".into())
            })?;
        let cur = pat
            .CurrentValue()
            .map_err(|e| UiaError::Platform(format!("RangeValue.CurrentValue: {e}")))?;
        let step = pat
            .CurrentSmallChange()
            .unwrap_or(1.0)
            .abs()
            .max(f64::EPSILON);
        let min = pat.CurrentMinimum().unwrap_or(f64::MIN);
        let max = pat.CurrentMaximum().unwrap_or(f64::MAX);
        let next = if increment {
            (cur + step).min(max)
        } else {
            (cur - step).max(min)
        };
        start(Step::Act)?;
        pat.SetValue(next)
            .map_err(|e| UiaError::Platform(format!("RangeValue.SetValue: {e}")))?;
        Ok(UiaActionOutcome::Done)
    }
}
