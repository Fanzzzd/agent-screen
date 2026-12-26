//! Where a window is, and moving it without focus.
use super::Gate;
use super::attach::ACT_TIMEOUT;
use super::hold::Hold;
use super::owner::Owners;
use super::parts::may_land;
use super::reach::process_of;
use super::win_impl::ask;
use crate::win::ccd::ScreenRect;
use crate::win::delivery::Began;
use crate::win::windows::{Begin, WindowError, is_moving, move_if_allowed};
use std::io;
use std::mem::size_of;
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_PARENT, GWL_STYLE, GetAncestor, GetSystemMetrics, GetWindowLongW, GetWindowRect, IsZoomed,
    MINMAXINFO, SM_CXMINTRACK, SM_CYMINTRACK, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    SetWindowPos, WM_GETMINMAXINFO, WS_CAPTION, WS_CHILD, WS_MAXIMIZEBOX,
};

/// The window whose title bar or border `hwnd` shows: itself for a window inside another,
/// or the window that contains it for a control that draws the title bar.
pub(super) fn framed(hwnd: HWND, top: HWND) -> HWND {
    let mut at = hwnd;
    while at != top {
        // SAFETY: reads the style and parent of a window handle.
        unsafe {
            if GetWindowLongW(at, GWL_STYLE).cast_unsigned() & WS_CAPTION == WS_CAPTION {
                return at;
            }
            at = GetAncestor(at, GA_PARENT);
        }
        if at.is_null() {
            return top;
        }
    }
    top
}

pub(in crate::win) fn bounds_of(hwnd: HWND) -> Result<ScreenRect, WindowError> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is valid writable memory.
    if unsafe { GetWindowRect(hwnd, &raw mut rect) } == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok(rect_of(rect))
}

fn rect_of(rect: RECT) -> ScreenRect {
    ScreenRect::new(
        rect.left,
        rect.top,
        (rect.right - rect.left).unsigned_abs(),
        (rect.bottom - rect.top).unsigned_abs(),
    )
}

/// The display that holds `hwnd`.
pub(in crate::win) fn display_of(hwnd: HWND) -> Result<ScreenRect, WindowError> {
    // SAFETY: plain struct, sized as the API requires.
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0);
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &raw mut info) == 0 {
            return Err(WindowError::Io(io::Error::last_os_error()));
        }
        Ok(rect_of(info.rcMonitor))
    }
}

/// `area` for the whole frame of `hwnd`, whose resize borders are wider than what shows.
pub(super) fn room_for(hwnd: HWND, area: ScreenRect) -> Result<ScreenRect, WindowError> {
    let frame = bounds_of(hwnd)?;
    let mut shown = RECT::default();
    // SAFETY: `shown` is valid writable memory of the size this attribute has.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS.cast_unsigned(),
            (&raw mut shown).cast(),
            u32::try_from(size_of::<RECT>()).unwrap_or(0),
        )
    };
    // Windows inside another have no frame of their own here.
    Ok(if read == 0 {
        area.grown_by_border(frame, rect_of(shown))
    } else {
        area
    })
}

/// Move or resize without taking focus or changing the stacking. Waits for the app.
fn set_frame(hwnd: HWND, to: ScreenRect) -> Result<(), WindowError> {
    let mut origin = POINT { x: to.x, y: to.y };
    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
    // SAFETY: `origin` is valid writable memory; the calls take any window handle.
    let ok = unsafe {
        // A window inside another is placed in its parent's coordinates.
        if GetWindowLongW(hwnd, GWL_STYLE).cast_unsigned() & WS_CHILD != 0 {
            ScreenToClient(GetAncestor(hwnd, GA_PARENT), &raw mut origin);
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            origin.x,
            origin.y,
            to.width.cast_signed(),
            to.height.cast_signed(),
            flags,
        )
    };
    if ok == 0 {
        Err(WindowError::Io(io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

/// The size `hwnd` has at least. Asked for less, it keeps that size and grows away from the
/// origin it was given.
pub(super) fn least_size(hwnd: HWND) -> (i32, i32) {
    // SAFETY: plain struct, and argument-only queries.
    let mut info: MINMAXINFO = unsafe {
        let mut info: MINMAXINFO = std::mem::zeroed();
        info.ptMinTrackSize.x = GetSystemMetrics(SM_CXMINTRACK);
        info.ptMinTrackSize.y = GetSystemMetrics(SM_CYMINTRACK);
        info
    };
    // Windows copies the struct to the other process and back.
    ask(hwnd, WM_GETMINMAXINFO, (&raw mut info) as LPARAM);
    (info.ptMinTrackSize.x, info.ptMinTrackSize.y)
}

/// Move what a press on a frame holds, as far as the pointer went to `to`. `gate` is asked with
/// the app of the window when the turn of the move comes. `while_goes_on` runs the start of the
/// move unless the press has ended or was cancelled by then, so a cancelled press or a Takeover
/// either comes after its start or stops it.
pub(super) fn drag_frame(
    began: &Began,
    raw: u64,
    (hold, owners): (Hold, Owners),
    to: (i32, i32),
    gate: Gate<'_>,
    while_goes_on: impl Fn(Begin<'_>) -> Result<(), WindowError> + Copy + Send + 'static,
) -> Result<(), WindowError> {
    let Hold::Frame {
        window,
        edges,
        from,
        display,
        area,
        least,
        at,
        moved,
    } = hold
    else {
        return Ok(());
    };
    // The app may have put its window elsewhere since the press, and a click leaves it there.
    if !moved && to == at {
        return Ok(());
    }
    let hwnd = window as HWND;
    // The display may have changed its size or place during the drag.
    if display_of(hwnd)? != display {
        return Err(WindowError::MovedAway(window as u64));
    }
    let place = if to == at {
        from
    } else {
        edges
            .apply(from, (to.0 - at.0, to.1 - at.1), least, area, display)
            .ok_or(WindowError::TooLarge(window as u64))?
    };
    let allowed = move |now| may_land(from, now, area, display);
    let may_start = || {
        gate(process_of(hwnd))?;
        owners.may_move(raw)?;
        while_goes_on(&mut || Ok(()))
    };
    drag_to(
        began,
        (raw, owners),
        (from, place),
        may_start,
        while_goes_on,
        allowed,
    )
}

/// Move or resize the window that `owners` hold during a drag that began at `from`. An app may
/// choose another place or size than `to`; the window goes back when that is not `allowed`. All
/// of that is one of the window's moves, so when a busy app gets to it late, a placement or a
/// return that was asked for since still comes after. `may_start` is asked when its turn comes,
/// and `while_goes_on` by the thread that moves the window, right before it does. A move that an
/// earlier one held up for too long never starts, nor does one of a window that has gone.
fn drag_to(
    began: &Began,
    (raw, owners): (u64, Owners),
    (from, to): (ScreenRect, ScreenRect),
    may_start: impl Fn() -> Result<(), WindowError>,
    while_goes_on: impl FnOnce(Begin<'_>) -> Result<(), WindowError> + Send + 'static,
    allowed: impl Fn(ScreenRect) -> bool + Send + 'static,
) -> Result<(), WindowError> {
    let window = owners.window() as usize;
    let step = move || {
        let hwnd = window as HWND;
        // The handle may have gone to another window since the move was let start.
        owners
            .may_move(raw)
            .map_err(|why| WindowError::NotSent(Box::new(why)))?;
        set_frame(hwnd, to)?;
        if allowed(bounds_of(hwnd)?) {
            return Ok(());
        }
        // Only whose window it is counts here. `may_move` would also refuse a panel that its app
        // put off the display, which is what has to go back.
        owners.check(raw)?;
        set_frame(hwnd, from)?;
        Err(WindowError::TooLarge(window as u64))
    };
    let while_same = move |begin: Begin<'_>| {
        owners.may_move(raw)?;
        while_goes_on(begin)
    };
    let windows = (raw, window as u64);
    move_if_allowed(began, windows, ACT_TIMEOUT, may_start, while_same, step)
}

/// Whether a double click on the title bar maximizes `hwnd`, or restores it.
pub(super) fn maximizes(hwnd: HWND) -> bool {
    // SAFETY: reads the state and style of a window handle.
    unsafe {
        IsZoomed(hwnd) != 0 || GetWindowLongW(hwnd, GWL_STYLE).cast_unsigned() & WS_MAXIMIZEBOX != 0
    }
}

/// Wait up to `within` until the moves of `hwnd` are done.
pub(super) fn wait_for_moves(hwnd: HWND, within: Duration) {
    let start = Instant::now();
    while is_moving(hwnd as usize as u64) && start.elapsed() < within {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::super::owner::tests::{Replaced, owners};
    use super::*;
    use crate::win::windows::{move_in_order, return_window};
    use std::ptr::null;
    use std::sync::mpsc::channel;
    use windows_sys::Win32::Foundation::{LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, SetParent, SetWindowLongW, UnregisterClassW, WINDOWPOS,
        WM_WINDOWPOSCHANGING, WNDCLASSW, WS_POPUP,
    };

    /// An app that keeps its window at least 300 pixels wide, however it is asked.
    unsafe extern "system" fn wide(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: `lparam` points to the struct that each message comes with.
        unsafe {
            match msg {
                WM_GETMINMAXINFO => {
                    (*(lparam as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 300, y: 200 };
                    0
                }
                WM_WINDOWPOSCHANGING => {
                    let to = &mut *(lparam as *mut WINDOWPOS);
                    if to.cx < 300 {
                        // Neither the size nor the place it was asked for.
                        (to.x, to.cx) = (to.x + 5, 300);
                    }
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// Run `act` on the window of such an app, 400 by 300 at (100, 50). The app reads nothing
    /// for `busy` first.
    fn with_wide_window(busy: Duration, act: impl FnOnce(HWND)) {
        let (made, window) = channel();
        let (stop, stopped) = channel::<()>();
        let app = std::thread::spawn(move || {
            let class: Vec<u16> = "AgentScreenWideTest\0".encode_utf16().collect();
            // SAFETY: the class and its name outlive the window, whose messages this thread
            // reads into valid writable memory.
            unsafe {
                let mut of: WNDCLASSW = std::mem::zeroed();
                of.lpfnWndProc = Some(wide);
                of.lpszClassName = class.as_ptr();
                RegisterClassW(&raw const of);
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    null(),
                    WS_POPUP,
                    100,
                    50,
                    400,
                    300,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                );
                made.send(hwnd as usize).unwrap();
                std::thread::sleep(busy);
                let mut msg: MSG = std::mem::zeroed();
                while stopped.try_recv().is_err() {
                    if PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        DispatchMessageW(&raw const msg);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                DestroyWindow(hwnd);
                UnregisterClassW(class.as_ptr(), null_mut());
            }
        });
        act(window.recv().unwrap() as HWND);
        stop.send(()).unwrap();
        app.join().unwrap();
    }

    const FROM: ScreenRect = ScreenRect::new(100, 50, 400, 300);
    const NARROW: ScreenRect = ScreenRect::new(468, 50, 32, 300);

    /// Drag the window of such an app to `to`, if `may_start`.
    fn drag(
        began: &Began,
        hwnd: HWND,
        to: ScreenRect,
        may_start: impl Fn() -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        let held = (hwnd as usize as u64, owners(hwnd, hwnd));
        drag_to(began, held, (FROM, to), may_start, |begin| begin(), inside)
    }

    fn inside(now: ScreenRect) -> bool {
        ScreenRect::new(0, 0, 600, 600).contains(now)
    }

    #[test]
    fn a_window_that_stays_wider_than_asked_goes_back_when_it_sticks_out() {
        with_wide_window(Duration::ZERO, |hwnd| {
            assert_eq!(least_size(hwnd), (300, 200));
            let right = ScreenRect::new(120, 60, 420, 300);
            let [moved, went_back] = [Began::default(), Began::default()];
            drag(&moved, hwnd, right, || Ok(())).unwrap();
            assert!(moved.get());
            assert_eq!(bounds_of(hwnd).unwrap(), right);
            assert!(drag(&went_back, hwnd, NARROW, || Ok(())).is_err());
            assert!(went_back.get());
            assert_eq!(bounds_of(hwnd).unwrap(), FROM);
        });
    }

    #[test]
    fn a_drag_whose_press_has_ended_moves_nothing() {
        with_wide_window(Duration::ZERO, |hwnd| {
            let right = ScreenRect::new(120, 60, 420, 300);
            let began = Began::default();
            let ended = || Err(WindowError::MovedAway(1));
            assert!(drag(&began, hwnd, right, ended).is_err());
            assert!(!began.get());
            assert_eq!(bounds_of(hwnd).unwrap(), FROM);
        });
    }

    /// Drag `held`, which a press on `top` holds, by 20 pixels. Windows gives the number of
    /// `goes` to another window once the move was let start, before it reaches the window.
    fn drag_while_replaced(top: HWND, held: HWND, goes: Option<HWND>) {
        let from = bounds_of(held).unwrap();
        let to = ScreenRect::new(from.x + 20, from.y, from.width, from.height);
        let began = Began::default();
        let (starts, goes) = (began.clone(), goes.map(|hwnd| hwnd as usize));
        let (keep, replaced) = channel();
        let while_goes_on = move |begin: Begin<'_>| {
            begin()?;
            assert!(starts.get(), "the move was let start");
            keep.send(goes.map(|hwnd| Replaced::new(hwnd as HWND))).ok();
            Ok(())
        };
        let press = (top as usize as u64, owners(top, held));
        let dragged = drag_to(
            &began,
            press,
            (from, to),
            || Ok(()),
            while_goes_on,
            |_| true,
        );
        let replaced = replaced.recv().unwrap();
        if replaced.is_some() {
            assert!(matches!(dragged, Err(WindowError::MovedAway(_))));
            assert!(!began.get(), "nothing was moved");
            assert_eq!(bounds_of(held).unwrap(), from);
        } else {
            dragged.unwrap();
            assert!(began.get());
            assert_eq!(bounds_of(held).unwrap(), to);
        }
    }

    #[test]
    fn a_window_that_got_the_number_after_the_start_is_not_moved() {
        with_wide_window(Duration::ZERO, |top| {
            for goes in [Some(top), None] {
                drag_while_replaced(top, top, goes);
            }
            with_wide_window(Duration::ZERO, |child| {
                // SAFETY: changes the style and parent of this test's windows.
                unsafe {
                    SetWindowLongW(child, GWL_STYLE, WS_CHILD.cast_signed());
                    SetParent(child, top);
                }
                for goes in [Some(child), Some(top), None] {
                    drag_while_replaced(top, child, goes);
                }
            });
        });
    }

    #[test]
    fn a_window_that_got_the_number_during_the_move_is_not_put_back() {
        with_wide_window(Duration::ZERO, |hwnd| {
            let (began, right) = (Began::default(), ScreenRect::new(120, 60, 420, 300));
            let press = (hwnd as usize as u64, owners(hwnd, hwnd));
            let (raw, (keep, replaced)) = (hwnd as usize, channel());
            let sticks_out = move |_| {
                keep.send(Replaced::new(raw as HWND)).ok();
                false
            };
            let start = |begin: Begin<'_>| begin();
            let dragged = drag_to(&began, press, (FROM, right), || Ok(()), start, sticks_out);
            let _replaced = replaced.recv().unwrap();
            assert!(matches!(dragged, Err(WindowError::MovedAway(_))));
            assert!(began.get(), "the first window was moved");
            assert_eq!(bounds_of(hwnd).unwrap(), right);
        });
    }

    #[test]
    fn a_title_bar_maximizes_only_a_window_that_can_be() {
        with_wide_window(Duration::ZERO, |hwnd| {
            for (style, can) in [
                (WS_POPUP | WS_CAPTION, false),
                (WS_POPUP | WS_CAPTION | WS_MAXIMIZEBOX, true),
            ] {
                // SAFETY: changes the style of this test's window.
                unsafe { SetWindowLongW(hwnd, GWL_STYLE, style.cast_signed()) };
                assert_eq!(maximizes(hwnd), can);
            }
        });
    }

    #[test]
    fn a_busy_app_that_resizes_its_window_later_does_not_leave_it_outside() {
        with_wide_window(ACT_TIMEOUT * 2, |hwnd| {
            let began = Began::default();
            let late = drag(&began, hwnd, NARROW, || Ok(()));
            assert!(matches!(late, Err(WindowError::Unresponsive(_))));
            assert!(began.get(), "the app moves its window once it reads again");
            wait_for_moves(hwnd, ACT_TIMEOUT * 10);
            assert_eq!(bounds_of(hwnd).unwrap(), FROM);
        });
    }

    #[test]
    fn a_drag_that_an_earlier_move_held_up_never_starts() {
        with_wide_window(Duration::ZERO, |hwnd| {
            let raw = hwnd as usize as u64;
            let (go, until) = channel::<()>();
            let earlier = move || {
                until.recv().ok();
                Ok(())
            };
            move_in_order(raw, Duration::ZERO, earlier).unwrap();
            let (began, right) = (Began::default(), ScreenRect::new(120, 60, 420, 300));
            let late = drag(&began, hwnd, right, || Ok(()));
            assert!(matches!(late, Err(WindowError::Unresponsive(_))));
            assert!(!began.get());
            drop(go);
            wait_for_moves(hwnd, ACT_TIMEOUT * 10);
            assert_eq!(bounds_of(hwnd).unwrap(), FROM);
        });
    }

    #[test]
    fn a_window_returned_during_a_late_drag_stays_where_it_was_returned_to() {
        with_wide_window(ACT_TIMEOUT * 2, |hwnd| {
            drag(&Began::default(), hwnd, NARROW, || Ok(())).unwrap_err();
            let home = ScreenRect::new(700, 60, 420, 310);
            return_window(hwnd as usize as u64, home).unwrap();
            wait_for_moves(hwnd, ACT_TIMEOUT * 10);
            assert_eq!(bounds_of(hwnd).unwrap(), home);
        });
    }
}
