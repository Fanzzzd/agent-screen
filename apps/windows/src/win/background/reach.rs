//! Which control takes input at a point, and whether it still may after each wait on its app.
use super::frame::{bounds_of, display_of};
use super::parts::{Part, part_of};
use super::win_impl::{ask, live};
use crate::win::ccd::ScreenRect;
use crate::win::windows::{WindowError, is_cloaked, pack_point_lparam, window_belongs_to_display};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx, GA_PARENT,
    GA_ROOT, GUITHREADINFO, GWL_STYLE, GetAncestor, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowLongW, GetWindowThreadProcessId, IsChild, IsIconic, IsWindowVisible, WM_NCHITTEST,
    WS_VISIBLE, WindowFromPoint,
};

/// What takes the pointer at a point of a window.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Spot {
    pub(super) hwnd: HWND,
    pub(super) part: Part,
    /// The control right at the point, which may let the pointer through to `hwnd`.
    under: HWND,
    /// Where the frame of `hwnd` was, if the point is on it.
    frame: Option<ScreenRect>,
}

impl Spot {
    /// Whether `top` still shows this at the point. This asks the app nothing, so it can be
    /// the last check before the input.
    pub(super) fn still_at(
        &self,
        raw: u64,
        top: HWND,
        (x, y): (i32, i32),
    ) -> Result<(), WindowError> {
        // Outside `top` it would be `top` itself that shows.
        let there = bounds_of(top)?.contains_point(x, y) && window_at(top, x, y) == self.under;
        let bounds = bounds_of(self.hwnd)?;
        if there && self.frame.is_none_or(|frame| frame == bounds) {
            return Ok(());
        }
        Err(WindowError::MovedAway(raw))
    }
}

/// The child of `top` under a screen point.
pub(super) fn window_at(top: HWND, x: i32, y: i32) -> HWND {
    // SAFETY: these queries take any point and return a window handle or null.
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if !hit.is_null() && GetAncestor(hit, GA_ROOT) == top {
            return hit;
        }
        // Another window covers the point: look only inside `top`.
        let mut hwnd = top;
        loop {
            let mut pt = POINT { x, y };
            if ScreenToClient(hwnd, &raw mut pt) == 0 {
                return hwnd;
            }
            let skip = CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT;
            let child = ChildWindowFromPointEx(hwnd, pt, skip);
            if child.is_null() || child == hwnd {
                return hwnd;
            }
            hwnd = child;
        }
    }
}

/// The top-level window at a screen point.
pub(super) fn window_over((x, y): (i32, i32)) -> HWND {
    #[cfg(test)]
    if let Some(cover) = tests::shown_over((x, y)) {
        return cover;
    }
    // SAFETY: takes any point, and reads the relation of a window handle.
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
}

pub(super) fn hit(raw: u64, x: i32, y: i32) -> Result<Spot, WindowError> {
    let top = live(raw)?;
    let under = window_at(top, x, y);
    let spot = hit_in(raw, top, under, (x, y))?;
    // The app may move the control away while it answers.
    still_in(raw, top, spot.hwnd)?;
    Ok(spot)
}

fn hit_in(raw: u64, top: HWND, under: HWND, (x, y): (i32, i32)) -> Result<Spot, WindowError> {
    let shows = |hwnd, part, frame| Spot {
        hwnd,
        part,
        under,
        frame,
    };
    let mut hwnd = under;
    loop {
        // The answer holds for the place the window had when asked.
        let bounds = bounds_of(hwnd)?;
        let answer = ask(hwnd, WM_NCHITTEST, pack_point_lparam(x, y))
            .ok_or(WindowError::Unresponsive(raw))?;
        match part_of(answer) {
            Part::Through if hwnd != top => {
                // SAFETY: reads the parent of a window handle.
                let parent = unsafe { GetAncestor(hwnd, GA_PARENT) };
                if parent.is_null() {
                    return Ok(shows(top, Part::Client, None));
                }
                hwnd = parent;
            }
            Part::Through => return Ok(shows(top, Part::Client, None)),
            Part::Client => return Ok(shows(hwnd, Part::Client, None)),
            part if bounds_of(hwnd)? == bounds => return Ok(shows(hwnd, part, Some(bounds))),
            _ => return Err(WindowError::MovedAway(raw)),
        }
    }
}

pub(super) fn contains(control: HWND, hwnd: HWND) -> bool {
    // SAFETY: reads the relation of two window handles.
    control == hwnd || unsafe { IsChild(control, hwnd) } != 0
}

/// Whether `control` still shows and takes input inside `top`, the window `raw` or a dialog of it. Each
/// wait gives the app time to move or disable a control, and the user to go to another window
/// of the app.
pub(super) fn still_ready(raw: u64, top: HWND, control: HWND) -> Result<(), WindowError> {
    still_in(raw, top, control)?;
    if is_hidden(control) {
        return Err(WindowError::MovedAway(raw));
    }
    takes_input(raw, control)?;
    leave_user_focus_to(raw, control)
}

pub(super) fn still_in(raw: u64, top: HWND, control: HWND) -> Result<(), WindowError> {
    live(control as usize as u64)?;
    if contains(top, control) && still_beside(raw, top)? {
        Ok(())
    } else {
        Err(WindowError::MovedAway(raw))
    }
}

/// Whether `other` is `raw`, or a window of the same app that shows on the same display.
pub(super) fn still_beside(raw: u64, other: HWND) -> Result<bool, WindowError> {
    let top = live(raw)?;
    if top == other {
        return Ok(true);
    }
    Ok(process_of(other) == process_of(top) && shows(other) && on_display_of(top, other)?)
}

/// Whether `top` shows at all. The core asks this of the window an agent named, and no one
/// else does of its dialogs.
pub(super) fn shows(top: HWND) -> bool {
    // SAFETY: reads the state of a window handle.
    unsafe { IsWindowVisible(top) != 0 && IsIconic(top) == 0 && !is_cloaked(top) }
}

pub(super) fn on_display_of(top: HWND, other: HWND) -> Result<bool, WindowError> {
    let display = display_of(top)?;
    Ok(display_of(other)? == display && window_belongs_to_display(bounds_of(other)?, display))
}

/// Whether a held control still shows and takes input. It may also move to a window of its app on the
/// same display, as a panel dragged out of its dock does.
pub(super) fn still_held(raw: u64, held: HWND) -> Result<(), WindowError> {
    // SAFETY: reads the relation of window handles.
    still_ready(raw, unsafe { GetAncestor(held, GA_ROOT) }, held)
}

/// `control`, which has to be a part of `raw` that the same app draws. Only the core may
/// allow input to another app that shows itself in this window.
pub(super) fn own_control(raw: u64, control: u64) -> Result<HWND, WindowError> {
    let (top, control) = (live(raw)?, live(control)?);
    if !contains(top, control) || process_of(control) != process_of(top) {
        return Err(WindowError::ForeignControl(raw));
    }
    Ok(control)
}

pub(super) fn thread_of(hwnd: HWND) -> u32 {
    // SAFETY: a null process pointer is allowed.
    unsafe { GetWindowThreadProcessId(hwnd, null_mut()) }
}

pub(super) fn front() -> HWND {
    // SAFETY: argument-free query.
    unsafe { GetForegroundWindow() }
}

/// The input state of `thread`, which it may share with other threads.
pub(super) fn input_of(thread: u32) -> Option<GUITHREADINFO> {
    // SAFETY: the struct is plain data, sized as the API requires.
    unsafe {
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = u32::try_from(size_of::<GUITHREADINFO>()).unwrap_or(0);
        (GetGUIThreadInfo(thread, &raw mut info) != 0).then_some(info)
    }
}

/// Whether the user may be typing in a window of `thread`, or of one that shares its keys and
/// focus: Windows attaches the threads of a window and of a control inside it.
pub(super) fn in_front(thread: u32) -> bool {
    let front = front();
    let active = || input_of(thread).is_some_and(|input| input.hwndActive == front);
    !front.is_null() && (thread_of(front) == thread || active())
}

pub(in crate::win) fn process_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: `pid` is valid writable memory.
    unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
    pid
}

/// A press or key moves focus inside the target's thread. While that thread also owns
/// the window the user is typing in, it would take the user's focus.
pub(super) fn leave_user_focus(raw: u64) -> Result<HWND, WindowError> {
    let top = live(raw)?;
    leave_user_focus_to(raw, top)?;
    Ok(top)
}

/// The same for `hwnd`, a control or dialog of `raw` that may live on another thread. A
/// wait gives the user time to switch windows, so this runs again after each one.
pub(super) fn leave_user_focus_to(raw: u64, hwnd: HWND) -> Result<(), WindowError> {
    // SAFETY: reads a window relation.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if front() != root && in_front(thread_of(hwnd)) {
        return Err(WindowError::AppInFront(raw));
    }
    Ok(())
}

/// Windows gives a window behind a dialog no pointer input.
pub(super) fn enabled(raw: u64, hwnd: HWND) -> Result<(), WindowError> {
    // SAFETY: reads window relations and state.
    if unsafe { IsWindowEnabled(GetAncestor(hwnd, GA_ROOT)) } == 0 {
        return Err(WindowError::BehindDialog(raw));
    }
    Ok(())
}

/// A disabled control takes no input, whether it, a parent or a dialog turned it off.
pub(super) fn takes_input(raw: u64, control: HWND) -> Result<(), WindowError> {
    enabled(raw, control)?;
    // SAFETY: reads the state of a window handle.
    if within_window(control).any(|hwnd| unsafe { IsWindowEnabled(hwnd) } == 0) {
        return Err(WindowError::Disabled(raw));
    }
    Ok(())
}

/// Whether `control`, or one it is in, is hidden inside its window.
pub(super) fn is_hidden(control: HWND) -> bool {
    // SAFETY: reads the style of a window handle.
    let style = |hwnd| unsafe { GetWindowLongW(hwnd, GWL_STYLE) }.cast_unsigned();
    within_window(control).any(|hwnd| style(hwnd) & WS_VISIBLE == 0)
}

/// Whether the user could see `control`, unless something covers it.
pub(super) fn is_shown(control: HWND) -> bool {
    // SAFETY: reads the relation of window handles.
    shows(unsafe { GetAncestor(control, GA_ROOT) }) && !is_hidden(control)
}

/// `control` and what it is in, without the top-level window.
fn within_window(control: HWND) -> impl Iterator<Item = HWND> {
    // SAFETY: reads the parents of window handles.
    let up = |hwnd, to| unsafe { GetAncestor(hwnd, to) };
    let root = up(control, GA_ROOT);
    std::iter::successors(Some(control), move |hwnd| Some(up(*hwnd, GA_PARENT)))
        .take_while(move |hwnd| !hwnd.is_null() && *hwnd != root)
}

#[cfg(test)]
pub(super) mod tests {
    use super::HWND;
    use parking_lot::Mutex;

    type At = (i32, i32);

    /// The window that seems to be over a point.
    static OVER: Mutex<Option<(At, usize)>> = Mutex::new(None);

    pub(super) fn shown_over(at: At) -> Option<HWND> {
        let over = *OVER.lock();
        over.filter(|(point, _)| *point == at)
            .map(|(_, hwnd)| hwnd as HWND)
    }

    /// From now on `hwnd` seems to be over `at`, where the desktop lets no test show a window.
    pub(in super::super) fn show_over(at: At, hwnd: HWND) {
        *OVER.lock() = Some((at, hwnd as usize));
    }

    pub(in super::super) fn show_real() {
        *OVER.lock() = None;
    }
}
