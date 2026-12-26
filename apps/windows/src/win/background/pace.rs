//! Whether an app keeps up with the messages posted to it.
use super::win_impl::{ask_within, post};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_PARENT, GWL_STYLE, GetAncestor, GetDesktopWindow, GetWindowLongW, ICON_BIG, ICON_SMALL,
    IsWindow, WM_GETICON, WM_NULL, WM_SETICON, WS_CAPTION,
};

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const TOKENS: u32 = 0x7fff_ffff;
/// Marks this far behind the newest one still count as later than an older one.
const SPAN: u32 = 1 << 20;
const PROBE: isize = 0x5ab1;
/// How many marks to know again. A window whose mark is forgotten takes no more.
const REMEMBERED: usize = 4096;

/// Whether a window has read what was posted to it. `Perhaps` stands for a window whose
/// thread has none that takes a mark.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Read {
    Yes,
    /// The window has gone, perhaps with what was posted to it.
    Gone,
    Perhaps,
    No,
}

/// The number of the newest mark. It starts later in each run of the app, so a mark that an
/// earlier run left on a window never counts.
static NEWEST: LazyLock<Mutex<u32>> = LazyLock::new(|| {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let seconds = now.map_or(0, |since| since.as_secs() % u64::from(TOKENS >> 10));
    Mutex::new(u32::try_from(seconds).unwrap_or(0) << 10)
});

/// Whether `mark` was posted no earlier than `wanted`.
const fn covers(mark: u32, wanted: u32) -> bool {
    mark != 0 && mark.wrapping_sub(wanted) & TOKENS < SPAN
}

/// Whether marks can go to a window of the thread of `hwnd`.
pub(super) fn marks_its_queue(hwnd: HWND) -> bool {
    queue_marker(hwnd, Instant::now() + READ_TIMEOUT).is_some()
}

/// The window that takes the marks for the queue of `hwnd`, which all windows of a thread
/// share. A mark is an icon number that nobody ever sees: Windows gives a thread with a window
/// on the desktop a hidden input method window, and a control shows no icon either.
fn queue_marker(hwnd: HWND, by: Instant) -> Option<HWND> {
    // SAFETY: only looks the window up. It also finds the one of a console, whose window claims
    // the thread of the program that runs in it.
    let input_method = unsafe { ImmGetDefaultIMEWnd(hwnd) };
    // SAFETY: these calls read the window's parent and style.
    let shows_no_icon = unsafe {
        GetAncestor(hwnd, GA_PARENT) != GetDesktopWindow()
            && GetWindowLongW(hwnd, GWL_STYLE).cast_unsigned() & WS_CAPTION != WS_CAPTION
    };
    [
        (!input_method.is_null(), input_method, true),
        (shows_no_icon, hwnd, false),
    ]
    .into_iter()
    .find_map(|(fits, window, hidden)| (fits && keeps_marks(window, hidden, by)).then_some(window))
}

/// Asks with the icon that marks do not use, so it disturbs none under way. The
/// icons that an app gives a window that is not `hidden` stay.
fn keeps_marks(window: HWND, hidden: bool, by: Instant) -> bool {
    let icon = |which: u32| ask_within(window, (WM_GETICON, which as usize, 0), by);
    let kept = || icon(ICON_BIG) == Some(PROBE);
    let unused = || icon(ICON_BIG) == Some(0) && icon(ICON_SMALL) == Some(0);
    let marked = || {
        let small = icon(ICON_SMALL).and_then(|small| u32::try_from(small).ok());
        small.is_some_and(|small| small == 0 || is_mark(window, small))
    };
    if kept() {
        return hidden || marked();
    }
    unused() && ask_within(window, (WM_SETICON, ICON_BIG as usize, PROBE), by).is_some() && kept()
}

/// Wait up to two seconds until the target has read everything posted to it so far.
pub(super) fn let_it_read(hwnd: HWND) -> Read {
    let_it_read_by(hwnd, Instant::now() + READ_TIMEOUT)
}

/// Wait until the target has read everything posted to it so far. A mark posted behind it
/// shows when the target got there.
pub(super) fn let_it_read_by(hwnd: HWND, by: Instant) -> Read {
    // SAFETY: `IsWindow` accepts any value.
    let gone = || unsafe { IsWindow(hwnd) } == 0;
    let or_gone = |read| if gone() { Read::Gone } else { read };
    let stuck = || or_gone(Read::No);
    let answers = || ask_within(hwnd, (WM_NULL, 0, 0), by).is_some();
    if !answers() {
        return stuck();
    }
    let Some(marker) = queue_marker(hwnd, by) else {
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(12));
            if !answers() {
                return stuck();
            }
        }
        return or_gone(Read::Perhaps);
    };
    let mut wanted = None;
    while !gone() {
        wanted = wanted.or_else(|| post_mark(marker));
        let seen = ask_within(marker, (WM_GETICON, ICON_SMALL as usize, 0), by);
        let seen = seen.and_then(|seen| u32::try_from(seen).ok());
        if let (Some(wanted), Some(seen)) = (wanted, seen)
            && covers(seen, wanted)
            && is_mark(marker, seen)
        {
            // Windows drops what a window that goes has not read.
            return or_gone(Read::Yes);
        }
        if Instant::now() >= by {
            return Read::No;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Read::Gone
}

/// The marks each window got that its thread may not have read, oldest first.
static POSTED: Mutex<VecDeque<(usize, u32)>> = Mutex::new(VecDeque::new());

/// Whether `icon` is a mark that `window` got, and not an icon of its app. It has read the
/// marks before it.
fn is_mark(window: HWND, icon: u32) -> bool {
    let window = window as usize;
    let mut posted = POSTED.lock();
    let Some(at) = posted.iter().position(|mark| *mark == (window, icon)) else {
        return false;
    };
    let mut nth = 0..;
    posted.retain(|(of, _)| nth.next() >= Some(at) || *of != window);
    true
}

/// Post the next mark, unless the queue is full. The lock keeps marks in the order of their
/// numbers.
fn post_mark(marker: HWND) -> Option<u32> {
    let mut newest = NEWEST.lock();
    *newest = (*newest & TOKENS) % TOKENS + 1;
    let mark = isize::try_from(*newest).ok()?;
    post(marker, WM_SETICON, ICON_SMALL as usize, mark).ok()?;
    let mut posted = POSTED.lock();
    while posted.len() >= REMEMBERED {
        posted.pop_front();
    }
    posted.push_back((marker as usize, *newest));
    Some(*newest)
}

#[cfg(test)]
mod tests {
    use super::super::hold::tests::{answer_sent, own_window_in};
    use super::super::key_state_tests::telling_app;
    use super::super::reach::thread_of;
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    #[test]
    fn a_control_that_gets_an_icon_of_its_app_keeps_it() {
        let (window, _told) = telling_app(&[]);
        let hwnd = window as HWND;
        let by = Instant::now() + READ_TIMEOUT;
        let takes_marks = |hidden| keeps_marks(hwnd, hidden, by);
        assert!(takes_marks(false));
        let first = post_mark(hwnd).unwrap();
        assert!(takes_marks(false));
        let last = post_mark(hwnd).unwrap();
        assert!(takes_marks(false));
        assert!(is_mark(hwnd, last) && !is_mark(hwnd, first));
        assert!(let_it_read(hwnd) == Read::Yes);
        let icon = isize::try_from(last).unwrap() + 1;
        ask_within(hwnd, (WM_SETICON, ICON_SMALL as usize, icon), by);
        assert!(!takes_marks(false));
        // An input method window shows nothing, and may have a mark of an earlier run.
        assert!(takes_marks(true));
    }

    #[test]
    fn an_icon_of_the_app_does_not_count_as_a_mark_that_was_read() {
        // This thread is the app: it answers sent messages and leaves posted ones.
        let hwnd = own_window_in(null_mut());
        let window = hwnd as usize;
        let waiting = std::thread::spawn(move || {
            let_it_read_by(window as HWND, Instant::now() + READ_TIMEOUT / 4) == Read::No
        });
        // The window of this thread that takes the marks.
        let marked = || {
            let posted = POSTED.lock();
            let mut windows = posted.iter().map(|(of, _)| *of as HWND);
            windows.find(|of| thread_of(*of) == thread_of(hwnd))
        };
        let marker = loop {
            assert!(!waiting.is_finished());
            answer_sent();
            if let Some(marker) = marked() {
                break marker;
            }
        };
        let icon = isize::try_from(*NEWEST.lock()).unwrap() + 1;
        // SAFETY: sends a message without pointers to a window of this thread.
        unsafe { SendMessageW(marker, WM_SETICON, ICON_SMALL as usize, icon) };
        while !waiting.is_finished() {
            answer_sent();
        }
        assert!(waiting.join().unwrap());
    }

    #[test]
    fn a_mark_covers_the_ones_before_it() {
        assert!(covers(7, 7) && covers(8, 7) && !covers(6, 7));
        assert!(covers(3, TOKENS - 1) && !covers(TOKENS - 1, 3));
        assert!(!covers(0, TOKENS));
    }
}
