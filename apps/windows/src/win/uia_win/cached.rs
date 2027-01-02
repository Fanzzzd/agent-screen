//! Reads all of a Chromium view, such as a page in Edge or an Electron app, in one call to its app.
//! Each answer over UI Automation is a trip to the app and back, and an element takes about 20 of
//! them one by one.

use super::{
    UiaNode, UiaPatterns, UiaWalkStep, VisitBudget, classify_step, read_value, rect_of,
    runtime_id_of,
};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationSelectionItemPattern, IUIAutomationValuePattern, TreeScope_Subtree,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId,
    UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_RangeValuePatternId,
    UIA_RuntimeIdPropertyId, UIA_ScrollItemPatternId, UIA_SelectionItemIsSelectedPropertyId,
    UIA_SelectionItemPatternId, UIA_TextPatternId, UIA_TogglePatternId,
    UIA_ValueIsReadOnlyPropertyId, UIA_ValuePatternId,
};
use windows::core::{BOOL, Result};

/// Asks for everything a [`UiaNode`] holds but the value, which waits until the element is known
/// not to be a password field.
pub(super) struct WholeView(pub(super) Option<Ask>);

/// Returns an element with all below it.
type Ask = Box<dyn Fn(&IUIAutomationElement) -> Result<IUIAutomationElement>>;

impl WholeView {
    pub(super) fn new(uia: &IUIAutomation) -> Self {
        let request = Self::request(uia).ok();
        Self(request.map(|request| -> Ask {
            // SAFETY: reads a valid element with a complete request.
            Box::new(move |elem| unsafe { elem.BuildUpdatedCache(&request) })
        }))
    }

    fn request(uia: &IUIAutomation) -> Result<IUIAutomationCacheRequest> {
        // SAFETY: fills in a cache request made here.
        unsafe {
            let request = uia.CreateCacheRequest()?;
            for property in [
                UIA_RuntimeIdPropertyId,
                UIA_ControlTypePropertyId,
                UIA_NamePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_ValueIsReadOnlyPropertyId,
                UIA_SelectionItemIsSelectedPropertyId,
            ] {
                request.AddProperty(property)?;
            }
            for pattern in [
                UIA_InvokePatternId,
                UIA_TogglePatternId,
                UIA_SelectionItemPatternId,
                UIA_ExpandCollapsePatternId,
                UIA_ValuePatternId,
                UIA_ScrollItemPatternId,
                UIA_RangeValuePatternId,
                UIA_TextPatternId,
            ] {
                request.AddPattern(pattern)?;
            }
            request.SetTreeScope(TreeScope_Subtree)?;
            request.SetTreeFilter(&uia.ControlViewCondition()?)?;
            Ok(request)
        }
    }

    /// `elem` with all below it, if its app answers that in one piece.
    ///
    /// Only Chromium is asked. Windows itself answers for classic controls, and leaves out list
    /// items of a large window without an error. WPF takes longer this way in a huge window.
    pub(super) fn of(&mut self, elem: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        let ask = self.0.as_ref()?;
        // SAFETY: reads a property of a valid element.
        let framework = unsafe { elem.CurrentFrameworkId() }.ok()?;
        if framework != "Chrome" {
            return None;
        }
        let whole = ask(elem);
        if whole.is_err() {
            // A hung app would fail again below this element, after the same long wait.
            self.0 = None;
        }
        whole.ok()
    }
}

/// The node of an element that [`WholeView::of`] brought along.
pub(super) fn node(elem: &IUIAutomationElement, depth: usize, budget: &mut VisitBudget) -> UiaNode {
    budget.visit();
    // SAFETY: reads what the request brought along with a valid element.
    unsafe {
        let has = |pattern: UIA_PATTERN_ID| elem.GetCachedPattern(pattern).is_ok();
        // Fail closed, as in `read_node_recursive`.
        let is_password = elem.CachedIsPassword().map_or(true, BOOL::as_bool);
        let value = elem
            .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok();
        let selection = elem
            .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .ok();
        UiaNode {
            runtime_id: runtime_id_of(elem),
            control_type: elem.CachedControlType().map_or(0, |c| c.0),
            name: elem
                .CachedName()
                .map_or_else(|_| String::new(), |b| b.display().to_string()),
            value: read_value(value.as_ref(), is_password),
            bounds: elem.CachedBoundingRectangle().ok().and_then(rect_of),
            enabled: elem.CachedIsEnabled().is_ok_and(BOOL::as_bool),
            focused: elem.CachedHasKeyboardFocus().is_ok_and(BOOL::as_bool),
            is_password,
            selected: selection
                .as_ref()
                .and_then(|p| p.CachedIsSelected().ok().map(BOOL::as_bool)),
            patterns: UiaPatterns {
                invoke: has(UIA_InvokePatternId),
                toggle: has(UIA_TogglePatternId),
                selection_item: selection.is_some(),
                expand_collapse: has(UIA_ExpandCollapsePatternId),
                value: value.is_some(),
                value_read_only: value
                    .as_ref()
                    .is_some_and(|p| p.CachedIsReadOnly().is_ok_and(BOOL::as_bool)),
                scroll_item: has(UIA_ScrollItemPatternId),
                range_value: has(UIA_RangeValuePatternId),
                text: has(UIA_TextPatternId),
            },
            children: children(elem, depth, budget),
        }
    }
}

fn children(elem: &IUIAutomationElement, depth: usize, budget: &mut VisitBudget) -> Vec<UiaNode> {
    // SAFETY: reads what the request brought along with a valid element.
    let list = match classify_step(unsafe { elem.GetCachedChildren() }) {
        UiaWalkStep::Element(list) => list,
        UiaWalkStep::End => return Vec::new(),
        UiaWalkStep::Error => {
            budget.missed();
            return Vec::new();
        }
    };
    // SAFETY: the length of a valid array.
    let length = unsafe { list.Length() }.unwrap_or(0);
    let mut children = Vec::new();
    for at in 0..length {
        if !budget.allows(depth) {
            break;
        }
        // SAFETY: an index inside a valid array.
        match unsafe { list.GetElement(at) } {
            Ok(child) => children.push(node(&child, depth + 1, budget)),
            Err(_) => budget.missed(),
        }
    }
    children
}
