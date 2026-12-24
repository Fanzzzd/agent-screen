//! Which window has the control that a press holds its button on.
use super::Press;
use super::hold::Gesture;
use super::owner::Owners;
use crate::win::windows::WindowError;
use parking_lot::Mutex;
use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};

/// The presses that ended, until the app has read the release.
static ENDING: Mutex<Vec<End>> = Mutex::new(Vec::new());

struct End {
    press: (u64, Press),
    owners: Owners,
    /// The press was cancelled during its release. What the release has yet to start stays out.
    cancelled: bool,
}

/// A press that no longer counts, but whose release the app may not have read.
pub(super) struct Ending((u64, Press));

impl Ending {
    pub(super) fn new(raw: u64, press: Press, owners: Owners) -> Self {
        let press = (raw, press);
        ENDING.lock().push(End {
            press,
            owners,
            cancelled: false,
        });
        Self(press)
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        let mut all = ENDING.lock();
        if let Some(at) = all.iter().position(|end| end.press == self.0) {
            all.swap_remove(at);
        }
    }
}

/// Stop what the release of `press` on `raw` has yet to start.
pub(super) fn cancel_release(raw: u64, press: Press) {
    let mut all = ENDING.lock();
    for end in all.iter_mut().filter(|end| end.press == (raw, press)) {
        end.cancelled = true;
    }
}

/// Run `start`, which must not wait, if the release of `press` on `raw` may still start
/// something and both its windows are the same. A cancellation comes after it.
pub(super) fn while_releasing(
    raw: u64,
    press: Press,
    start: impl FnOnce() -> Result<(), WindowError>,
) -> Result<(), WindowError> {
    let all = ENDING.lock();
    all.iter()
        .find(|end| end.press == (raw, press) && !end.cancelled)
        .ok_or(WindowError::MovedAway(raw))?
        .owners
        .check(raw)?;
    start()
}

/// The window that now has the control `press` on `raw` holds, until its button is up.
pub fn held_in(raw: u64, press: Press) -> Option<u64> {
    let ending = || {
        let all = ENDING.lock();
        let this = all.iter().find(|end| end.press == (raw, press));
        this.map(|end| end.owners)
    };
    let owners = Gesture::of(raw, press).owners().or_else(ending)?;
    // Another window that got the number of the control has no part in the press.
    let control = owners.hold().then(|| owners.window())?;
    // SAFETY: reads the relation of window handles.
    let root = unsafe { GetAncestor(control, GA_ROOT) };
    (!root.is_null()).then_some(root as usize as u64)
}
