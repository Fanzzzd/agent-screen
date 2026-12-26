//! Whose window a handle was when a press chose it. Windows may give the number of a window that
//! went to a new one, of the same app or another, which must not get what ends the press.
use super::reach::{process_of, still_in};
use crate::win::windows::{WindowError, read_class_name};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetWindowThreadProcessId};

/// A window together with the thread that made it, which it keeps for life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Owner {
    window: usize,
    process: u32,
    thread: u32,
}

impl Owner {
    /// `None` when the window has gone.
    pub(super) fn of(hwnd: HWND) -> Option<Self> {
        let mut process = 0;
        // SAFETY: `process` is valid writable memory, and any handle may be asked about.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &raw mut process) };
        #[cfg(test)]
        let thread = tests::seen_thread(hwnd, thread);
        (thread != 0).then_some(Self {
            window: hwnd as usize,
            process,
            thread,
        })
    }

    /// Whether the handle still stands for this window.
    pub(super) fn still(self) -> bool {
        Self::of(self.window as HWND) == Some(self)
    }

    pub(super) const fn window(self) -> HWND {
        self.window as HWND
    }
}

/// The top-level window of a press, and the window that the press holds.
#[derive(Clone, Copy, Debug)]
pub(super) struct Owners {
    top: Owner,
    held: Owner,
}

impl Owners {
    pub(super) fn new(raw: u64, top: Owner, held: HWND) -> Result<Self, WindowError> {
        let held = Owner::of(held).ok_or(WindowError::MovedAway(raw))?;
        Ok(Self { top, held })
    }

    /// The same press, which holds `window`.
    pub(super) fn holding(self, raw: u64, window: HWND) -> Result<Self, WindowError> {
        if self.held.window == window as usize {
            return Ok(self);
        }
        Self::new(raw, self.top, window)
    }

    /// Refuse input once either handle stands for another window.
    pub(super) fn check(self, raw: u64) -> Result<(), WindowError> {
        (self.top.still() && self.held.still())
            .then_some(())
            .ok_or(WindowError::MovedAway(raw))
    }

    /// Whether the held window may get what ends the press. It may have moved to another window
    /// of its app since, as a panel dragged out of its dock does, or out of every window.
    pub(super) fn hold(self) -> bool {
        if !self.held.still() {
            return false;
        }
        // SAFETY: reads the relation of window handles.
        let root = unsafe { GetAncestor(self.held.window as HWND, GA_ROOT) };
        [self.top.process, self.held.process].contains(&process_of(root))
            // What holds the windows that are in none.
            || read_class_name(root) == "Message"
    }

    /// Refuse to move the held window once either handle stands for another window, or once it
    /// is in none that its app shows beside `raw`.
    pub(super) fn may_move(self, raw: u64) -> Result<(), WindowError> {
        self.check(raw)?;
        // SAFETY: reads the relation of window handles.
        let root = unsafe { GetAncestor(self.window(), GA_ROOT) };
        still_in(raw, root, self.window())
    }

    pub(super) const fn window(self) -> HWND {
        self.held.window()
    }

    pub(super) const fn held(self) -> Owner {
        self.held
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::hold::tests::own_window;
    use super::*;
    use parking_lot::Mutex;

    /// The windows that went, whose handles Windows gave to others.
    static REPLACED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    /// The thread that `hwnd` seems to have.
    pub(super) fn seen_thread(hwnd: HWND, thread: u32) -> u32 {
        thread + u32::from(thread != 0 && REPLACED.lock().contains(&(hwnd as usize)))
    }

    /// While this lives, the handle stands for the window of another thread.
    pub(in super::super) struct Replaced(usize);

    impl Replaced {
        pub(in super::super) fn new(hwnd: HWND) -> Self {
            REPLACED.lock().push(hwnd as usize);
            Self(hwnd as usize)
        }
    }

    impl Drop for Replaced {
        fn drop(&mut self) {
            REPLACED.lock().retain(|window| *window != self.0);
        }
    }

    /// The owners of a press on `raw` that holds `hwnd`.
    pub(in super::super) fn owners(raw: HWND, hwnd: HWND) -> Owners {
        let raw_id = raw as usize as u64;
        Owners::new(raw_id, Owner::of(raw).unwrap(), hwnd).unwrap()
    }

    /// As if another thread had made the window of the handle, which Windows gave away again.
    pub(in super::super) fn reused(mut owners: Owners) -> Owners {
        owners.held.thread += 1;
        owners
    }

    #[test]
    fn a_handle_that_stands_for_another_window_gets_nothing() {
        let hwnd = own_window();
        let press = owners(hwnd, hwnd);
        press.check(1).unwrap();
        assert!(press.hold());
        let other_thread = reused(press);
        let mut other_app = press;
        other_app.held.process += 1;
        for gone in [other_thread, other_app] {
            assert!(gone.check(1).is_err());
            assert!(!gone.hold());
        }
        // Its window went, but the control still has the button.
        let mut other_top = press;
        other_top.top.thread += 1;
        assert!(other_top.check(1).is_err());
        assert!(other_top.hold());
    }
}
