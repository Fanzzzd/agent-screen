//! Which threads share an input queue, and with it their focus and pressed keys.
use super::parts::joined;
use super::reach::{input_of, thread_of};
use windows_sys::Win32::Foundation::{HWND, LPARAM, TRUE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GetWindow,
};
use windows_sys::core::BOOL;

/// Whether `one` and `other` share their input. Windows attaches the threads of a window and
/// of a control in it or a dialog of it, and tells of no other way to see that while neither
/// thread has an active window.
pub(super) fn share_input(one: u32, other: u32) -> bool {
    let active = |thread| input_of(thread).map(|input| input.hwndActive);
    one == other
        || active(one).is_some_and(|window| !window.is_null() && active(other) == Some(window))
        || joined(&attached(), one).contains(&other)
}

/// The threads that each top-level window attaches to each other.
fn attached() -> Vec<Vec<u32>> {
    let threads = |top: HWND| {
        // SAFETY: reads the relation of window handles.
        let owner = unsafe { GetWindow(top, GW_OWNER) };
        // SAFETY: `add` only writes to the vector, which outlives the call.
        let inside = listed(|list| unsafe { EnumChildWindows(top, Some(add), list) });
        let windows = [top, owner].into_iter().chain(inside);
        let mut threads: Vec<u32> = windows.map(thread_of).filter(|of| *of != 0).collect();
        threads.sort_unstable();
        threads.dedup();
        threads
    };
    // SAFETY: as above.
    let tops = listed(|list| unsafe { EnumWindows(Some(add), list) });
    let groups = tops.into_iter().map(threads);
    groups.filter(|group| group.len() > 1).collect()
}

fn listed(enumerate: impl FnOnce(LPARAM) -> BOOL) -> Vec<HWND> {
    let mut list: Vec<HWND> = Vec::new();
    enumerate(&raw mut list as LPARAM);
    list
}

unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `listed` passes its vector.
    unsafe { (*(list as *mut Vec<HWND>)).push(hwnd) };
    TRUE
}

#[cfg(test)]
mod tests {
    use super::super::attach::tests::{front_window, show};
    use super::super::attach::{ACT_TIMEOUT, try_reserve};
    use super::super::held_button::HeldState;
    use super::super::hold::tests::slow_app;
    use super::*;
    use crate::win::windows::{MouseButton, WindowError};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GWL_STYLE, SetParent, SetWindowLongW, WM_NULL, WS_CHILD,
    };

    #[test]
    fn windows_that_share_their_input_hold_a_button_one_after_the_other() {
        let (windows, _, _stop) = slow_app(1, Duration::ZERO, WM_NULL);
        let (first, second, control) = (windows[0] as HWND, front_window(), front_window());
        let (one, other) = (thread_of(first), thread_of(second));
        assert!(one != other && !share_input(one, other));
        // SAFETY: the control belongs to this thread.
        unsafe {
            SetWindowLongW(control, GWL_STYLE, WS_CHILD.cast_signed());
            SetParent(control, first);
        }
        assert!(share_input(one, other) && share_input(other, one));
        show(first);
        let held = HeldState::of(first, MouseButton::Left, || Ok(())).unwrap();
        assert!(held.keep());
        let next = HeldState::of(second, MouseButton::Left, || Ok(()));
        assert!(matches!(next, Err(WindowError::ButtonHeld(_))));
        assert!(held.keep());
        assert!(try_reserve(other, None).is_err());
        drop(held);
        let start = Instant::now();
        while try_reserve(other, None).is_err() {
            assert!(start.elapsed() < ACT_TIMEOUT * 4);
            std::thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: both windows belong to this thread.
        unsafe {
            DestroyWindow(control);
            DestroyWindow(second);
        }
        assert!(!share_input(one, other));
    }
}
