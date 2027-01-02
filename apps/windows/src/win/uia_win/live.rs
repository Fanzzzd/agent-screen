//! Asks a Chromium window, such as Edge or an Electron app, for one element in one call.

use super::runtime_id_of;
use crate::win::windows::read_class_name;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_ARRAY, VT_I4};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, IUIAutomationElement, TreeScope_Subtree,
    UIA_RuntimeIdPropertyId,
};
use windows::core::Result;

/// The element with this runtime id, when the window is Chromium's and says it has it.
///
/// Windows itself answers for classic controls, and misses list items of a large window. Other
/// frameworks gain little, and would pay for this on top of a search one by one.
pub(super) fn ask_chromium(
    uia: &IUIAutomation,
    hwnd: HWND,
    root: &IUIAutomationElement,
    id: &[i32],
) -> Option<IUIAutomationElement> {
    if !read_class_name(hwnd.0).starts_with("Chrome_WidgetWin_") {
        return None;
    }
    let condition = with_id(uia, id).ok()?;
    // SAFETY: searches a valid element with a valid condition.
    let found = unsafe { root.FindFirst(TreeScope_Subtree, &condition) }.ok()?;
    (runtime_id_of(&found) == id).then_some(found)
}

fn with_id(uia: &IUIAutomation, id: &[i32]) -> Result<IUIAutomationCondition> {
    let length = u32::try_from(id.len())?;
    // SAFETY: the VARIANT owns the array from the start and frees it, and each index is inside it.
    unsafe {
        let array = SafeArrayCreateVector(VT_I4, 0, length);
        let mut value = VARIANT::default();
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VARENUM(VT_ARRAY.0 | VT_I4.0);
        inner.Anonymous.parray = array;
        for (at, part) in (0i32..).zip(id) {
            SafeArrayPutElement(array, &raw const at, std::ptr::from_ref(part).cast())?;
        }
        uia.CreatePropertyCondition(UIA_RuntimeIdPropertyId, &value)
    }
}
