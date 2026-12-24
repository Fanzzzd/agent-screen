//! Which window has the control that a press holds its button on.
use super::Press;
use super::hold::{Gesture, Hold};
use parking_lot::Mutex;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};

/// The controls of presses that ended, until the app has read the release.
static ENDING: Mutex<Vec<(u64, Press, usize)>> = Mutex::new(Vec::new());

/// A press that no longer counts, but whose release the app may not have read.
pub(super) struct Ending((u64, Press, usize));

impl Ending {
    pub(super) fn new(raw: u64, press: Press, control: HWND) -> Self {
        let ending = (raw, press, control as usize);
        ENDING.lock().push(ending);
        Self(ending)
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        let mut all = ENDING.lock();
        if let Some(at) = all.iter().position(|ending| *ending == self.0) {
            all.swap_remove(at);
        }
    }
}

/// The window that now has the control `press` on `raw` holds, until its button is up.
pub fn held_in(raw: u64, press: Press) -> Option<u64> {
    let ending = || {
        let all = ENDING.lock();
        let this = all
            .iter()
            .find(|(window, of, _)| (*window, *of) == (raw, press));
        this.map(|(.., control)| *control as HWND)
    };
    let held = Gesture::of(raw, press).held().map(Hold::window);
    let control = held.or_else(ending)?;
    // SAFETY: reads the relation of window handles.
    let root = unsafe { GetAncestor(control, GA_ROOT) };
    (!root.is_null()).then_some(root as usize as u64)
}
