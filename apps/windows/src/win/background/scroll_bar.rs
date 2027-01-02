//! Standard scroll bars, whose presses become the scroll commands they stand for.
use super::hold::{Gesture, Hold};
use super::owner::Owner;
use super::parts::{Grab, Track, fits_a_message};
use super::win_impl::{last_error, post_when_room, send};
use crate::win::delivery::Began;
use crate::win::windows::WindowError;
use std::mem::size_of;
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetScrollBarInfo, GetScrollInfo, OBJID_HSCROLL, OBJID_VSCROLL, SB_ENDSCROLL, SB_HORZ,
    SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_VERT, SCROLLBARINFO, SCROLLINFO, SIF_ALL,
    WM_HSCROLL, WM_VSCROLL,
};

fn axis(vertical: bool, x: i32, y: i32) -> i32 {
    if vertical { y } else { x }
}

pub(super) fn scroll_message(
    began: &Began,
    hwnd: HWND,
    vertical: bool,
    code: i32,
    position: i32,
) -> Result<(), WindowError> {
    let (msg, wparam) = scroll_bar_message(vertical, code, position);
    send(began, hwnd, msg, wparam, 0)
}

pub(super) fn scroll_bar_message(vertical: bool, code: i32, position: i32) -> (u32, WPARAM) {
    let msg = if vertical { WM_VSCROLL } else { WM_HSCROLL };
    let low = usize::try_from(code).unwrap_or(0);
    let high = usize::from(position.to_le_bytes()[0]) | usize::from(position.to_le_bytes()[1]) << 8;
    (msg, low | (high << 16))
}

/// Press the bar of `on`, whose identity was read before anything was sent.
pub(super) fn press_scroll_bar(
    began: &Began,
    on: Owner,
    vertical: bool,
    x: i32,
    y: i32,
) -> Result<Hold, WindowError> {
    let hwnd = on.window();
    // SAFETY: plain structs filled by the calls below, sized as the API requires.
    let (mut bar, mut info): (SCROLLBARINFO, SCROLLINFO) = unsafe { std::mem::zeroed() };
    bar.cbSize = u32::try_from(size_of::<SCROLLBARINFO>()).unwrap_or(0);
    info.cbSize = u32::try_from(size_of::<SCROLLINFO>()).unwrap_or(0);
    info.fMask = SIF_ALL;
    let (object, which) = if vertical {
        (OBJID_VSCROLL, SB_VERT)
    } else {
        (OBJID_HSCROLL, SB_HORZ)
    };
    // SAFETY: both structs are valid and sized.
    let known = unsafe {
        GetScrollBarInfo(hwnd, object, &raw mut bar) != 0
            && GetScrollInfo(hwnd, which, &raw mut info) != 0
    };
    if !known {
        return Err(last_error());
    }
    let rect = bar.rcScrollBar;
    let (start, end) = (
        axis(vertical, rect.left, rect.top),
        axis(vertical, rect.right, rect.bottom),
    );
    let track = Track {
        length: end - start,
        arrow: bar.dxyLineButton,
        thumb_start: bar.xyThumbTop,
        thumb_end: bar.xyThumbBottom,
    };
    let at = axis(vertical, x, y);
    let code = match track.grab(at - start) {
        Grab::LineBack => SB_LINEUP,
        Grab::LineForward => SB_LINEDOWN,
        Grab::PageBack => SB_PAGEUP,
        Grab::PageForward => SB_PAGEDOWN,
        Grab::Thumb => {
            let page = i32::try_from(info.nPage).unwrap_or(0);
            let range = (info.nMin, info.nMax - (page - 1).max(0));
            if !fits_a_message(range) {
                return Err(WindowError::NeedsRealInput);
            }
            return Ok(Hold::Thumb {
                window: hwnd as usize,
                vertical,
                track,
                at,
                start: info.nPos,
                range,
            });
        }
    };
    press_part(began, on, vertical, code)?;
    Ok(Hold::Done {
        window: hwnd as usize,
    })
}

pub(super) fn press_part(
    began: &Began,
    on: Owner,
    vertical: bool,
    code: i32,
) -> Result<(), WindowError> {
    if !on.still() {
        return Err(WindowError::MovedAway(on.window() as usize as u64));
    }
    scroll_message(began, on.window(), vertical, code, 0)?;
    let (msg, wparam) = scroll_bar_message(vertical, SB_ENDSCROLL, 0);
    post_when_room(on, (msg, wparam, 0)).map(drop)
}

pub(super) fn drag_thumb(
    began: &Began,
    hold: Hold,
    (x, y): (i32, i32),
    code: i32,
) -> Result<(), WindowError> {
    let Hold::Thumb {
        window,
        vertical,
        track,
        at,
        start,
        range,
    } = hold
    else {
        return Ok(());
    };
    let to = track.dragged(start, axis(vertical, x, y) - at, range.0, range.1);
    scroll_message(began, window as HWND, vertical, code, to)
}

/// Post wheel messages, one for each axis, and ask whether it is `allowed` right before each. A
/// refusal after the first leaves that one sent. Those that say a button is down go out only
/// while `holder` holds it.
pub(super) fn post_wheel(
    began: &Began,
    hwnd: HWND,
    steps: &[(u32, WPARAM)],
    lparam: LPARAM,
    holder: Option<Gesture>,
    allowed: impl Fn() -> Result<(), WindowError>,
) -> Result<(), WindowError> {
    steps.iter().try_for_each(|&(msg, wparam)| {
        allowed()?;
        let deliver = || send(began, hwnd, msg, wparam, lparam);
        match holder {
            Some(gesture) => gesture.while_held(deliver),
            None => deliver(),
        }
    })
}
