//! The one mouse button that the windows of a thread can hold, and how long the app sees it as
//! down.
use super::attach::{ACT_TIMEOUT, Attached, edit_key_state, is_down, reserve, try_reserve};
use super::frame::{bounds_of, display_of};
use super::reach::{in_front, is_shown, thread_of};
use super::shared_input::share_input;
use crate::win::ccd::ScreenRect;
use crate::win::uia::ACTION_TIMEOUT;
use crate::win::windows::{MouseButton, WindowError, window_belongs_to_display};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HWND};
use windows_sys::Win32::System::Threading::{
    GetExitCodeThread, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};

/// What a shown button does next.
pub(super) enum Next {
    /// Go on to the next stage: showing the button, then the press.
    Keep,
    /// Show it as up, and drop this once it is.
    Up(Sender<()>),
}

/// What became of the attachment that shows a button, which lasts as long as its sender. The
/// lock settles who clears the button.
pub(super) enum Place {
    Shown(Sender<Next>),
    /// Re-attached after another attachment took its place and finished.
    Reattached(Sender<Next>),
    /// The button is up, and the app may not have read its release.
    Up {
        _attached: Sender<Next>,
    },
    /// Another attachment needed the place, so the button is still shown.
    Replaced,
    /// The button is to be cleared, and this disconnects once it is.
    Owed(Receiver<()>),
    Ended,
}

impl Place {
    pub(super) fn make_room(&mut self) {
        match self {
            Self::Shown(_) | Self::Reattached(_) => *self = Self::Replaced,
            Self::Up { .. } => *self = Self::Ended,
            Self::Replaced | Self::Owed(_) | Self::Ended => {}
        }
    }
}

/// Buttons and keys that threads still see as held after their press. Whatever attaches to the thread
/// clears them, first and last.
pub(super) static OWED: Mutex<Vec<Owed>> = Mutex::new(Vec::new());

pub(super) struct Owed {
    pub(super) shown: Shown,
    /// Dropped once the button is cleared, which tells whoever waits for it.
    _clearing: Sender<()>,
}

/// Whether `thread` still runs, or Windows does not tell.
fn runs(thread: u32) -> bool {
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: reads the state of a thread through a handle that is closed right after.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = STILL_ACTIVE;
        GetExitCodeThread(handle, &raw mut code);
        CloseHandle(handle);
        code == STILL_ACTIVE
    }
}

/// The threads where a button is held. The windows of threads that share their input share one
/// mouse, so only one of them can hold a button at a time.
static HOLDING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The only hold in a thread, until this drops.
struct Turn(u32);

impl Turn {
    /// Gives the hold before it a moment to end. `None` when it goes on.
    fn wait(thread: u32) -> Option<Self> {
        let deadline = Instant::now() + ACT_TIMEOUT;
        loop {
            {
                let mut holding = HOLDING.lock();
                if !holding.iter().any(|held| share_input(*held, thread)) {
                    holding.push(thread);
                    return Some(Self(thread));
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        HOLDING.lock().retain(|thread| *thread != self.0);
    }
}

/// Whether the user can only be elsewhere than in the windows of `thread`: the pressed control
/// still shows, no window of the thread is in front, and its window still belongs to
/// `display`.
pub(super) fn user_stays_out(hwnd: HWND, thread: u32, display: ScreenRect) -> bool {
    // SAFETY: reads the relation of window handles.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    thread_of(hwnd) == thread
        && is_shown(hwnd)
        && !in_front(thread)
        && display_of(root).is_ok_and(|now| now == display)
        && bounds_of(root).is_ok_and(|bounds| window_belongs_to_display(bounds, display))
}

/// How long a press may take to go out. A check in between may hang on the app, and then
/// nothing drops the state.
const PENDING: Duration = ACTION_TIMEOUT;

/// How often to look whether the user came to the thread that shares its keys.
pub(super) const WATCH: Duration = Duration::from_millis(20);

/// A button or key that a thread sees as held, and where its window was then.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Shown {
    window: usize,
    pub(super) thread: u32,
    display: ScreenRect,
    vk: u16,
}

impl Shown {
    fn users_are_out(self) -> bool {
        user_stays_out(self.window as HWND, self.thread, self.display)
    }

    /// Whether the button may still be shown. It ends once the user may work in a window of the
    /// thread, which shares these keys, or when the press has not gone out in time.
    fn lasts(self, kept: bool, start: Instant) -> bool {
        (kept || start.elapsed() < PENDING) && self.users_are_out()
    }

    /// Windows keeps the state after the threads detach, so it has to be cleared. A user who
    /// came to the app may hold the button themselves, and one who is elsewhere holds it for
    /// another. False when Windows refuses.
    pub(super) fn clear(self, attached: &Attached) -> bool {
        #[cfg(test)]
        if tests::REFUSED.lock().contains(&self.thread) {
            return false;
        }
        in_front(self.thread) && is_down(self.vk)
            || edit_key_state(attached, |keys| keys[usize::from(self.vk)] &= 0x7F)
    }

    /// Have the button cleared by the attachment that has its place, or by one of its own
    /// once that has ended. What this returns disconnects then.
    fn owe(self) -> Receiver<()> {
        let (clearing, cleared) = channel();
        self.owe_to(clearing);
        cleared
    }

    /// `clearing` is dropped once the button is cleared.
    fn owe_to(self, clearing: Sender<()>) {
        OWED.lock().push(Owed {
            shown: self,
            _clearing: clearing,
        });
        std::thread::spawn(move || {
            while OWED.lock().iter().any(|owed| owed.shown == self) {
                if let Ok(_leave) = try_reserve(self.thread, None)
                    && Attached::to_thread(self.thread).is_none()
                    && !runs(self.thread)
                {
                    OWED.lock().retain(|owed| owed.shown != self);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
    }

    /// Keeps watching an attached button until it ends or its channel disconnects.
    /// Returns whether the button may have been replaced (disconnected without a pending `Up`).
    fn hold_attached(
        self,
        place: &Mutex<Place>,
        attached: &Attached,
        going: &Receiver<Next>,
        kept: &mut bool,
        start: Instant,
    ) -> bool {
        let mut up = None;
        loop {
            match going.recv_timeout(WATCH) {
                Ok(Next::Keep) => *kept = true,
                Ok(Next::Up(is_up)) => up = Some(is_up),
                Err(RecvTimeoutError::Timeout) => {}
                // `Place` tells who clears the button.
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if up.is_some() && self.clear(attached) {
                up = None;
            }
            if !self.lasts(*kept, start) {
                let mut now = place.lock();
                if self.clear(attached) {
                    if matches!(
                        *now,
                        Place::Shown(_) | Place::Reattached(_) | Place::Up { .. } | Place::Replaced
                    ) {
                        *now = Place::Ended;
                    }
                } else {
                    let asked = going.try_iter().filter_map(|next| match next {
                        Next::Up(is_up) => Some(is_up),
                        Next::Keep => None,
                    });
                    match up.or_else(|| asked.last()) {
                        Some(is_up) => self.owe_to(is_up),
                        None => *now = Place::Owed(self.owe()),
                    }
                }
                return false;
            }
        }
        if let Some(is_up) = up {
            self.owe_to(is_up);
            return false;
        }
        true
    }

    /// Watches a replaced button until it ends or its slot frees up so it can re-attach.
    ///
    /// Windows resets a detached thread's synthetic key state whenever another thread in the
    /// session calls `SetKeyboardState`, so re-attaching after the displacing attachment finishes
    /// keeps the held button visible to the app.
    fn watch_replaced(
        self,
        place: &Arc<Mutex<Place>>,
        lasts: impl Fn() -> bool,
    ) -> Option<(Sender<()>, Attached, Receiver<Next>)> {
        let mut first = true;
        loop {
            {
                let mut now = place.lock();
                if !matches!(*now, Place::Replaced) {
                    return None;
                }
                if !lasts() {
                    *now = Place::Owed(self.owe());
                    return None;
                }
            }
            if !first
                && let Ok(leave) = try_reserve(self.thread, Some(place))
                && let Some(attached) = Attached::to(self.window as HWND)
            {
                let mut now = place.lock();
                if !matches!(*now, Place::Replaced) {
                    return None;
                }
                if !lasts() {
                    *now = if self.clear(&attached) {
                        Place::Ended
                    } else {
                        Place::Owed(self.owe())
                    };
                    return None;
                }
                if edit_key_state(&attached, |keys| keys[usize::from(self.vk)] |= 0x80) {
                    let (go, going) = channel();
                    *now = Place::Reattached(go);
                    return Some((leave, attached, going));
                }
            }
            first = false;
            std::thread::sleep(WATCH);
        }
    }
}

/// Have `keys`, which the attached thread may still see as held, cleared like a button. `hwnd`
/// got them, and may be gone.
pub(super) fn owe_keys(attached: &Attached, hwnd: HWND, keys: impl Iterator<Item = u16>) {
    // SAFETY: reads the relation of window handles.
    let display = display_of(unsafe { GetAncestor(hwnd, GA_ROOT) });
    for vk in keys {
        let shown = Shown {
            window: hwnd as usize,
            thread: attached.thread(),
            display: display
                .as_ref()
                .copied()
                .unwrap_or(ScreenRect::new(0, 0, 0, 0)),
            vk,
        };
        shown.owe();
    }
}

/// Holds a button in the windows of a thread, and shows it as held to an app that asks for it,
/// until this is dropped. The showing ends by itself when `keep` does not follow in time, or
/// once the user may work in the app. Another attachment may take its place, and the app still
/// sees the button as held then.
pub(super) struct HeldState {
    place: Arc<Mutex<Place>>,
    shown: Shown,
    /// Ends after the button has been cleared or is owed.
    _turn: Turn,
}

impl HeldState {
    /// Refused while another window of the thread holds a button. The app sees no held button
    /// when Windows refuses, or the app does not answer in time. `check` runs once attached,
    /// before anything changes.
    pub(super) fn of(
        hwnd: HWND,
        button: MouseButton,
        check: impl FnOnce() -> Result<(), WindowError>,
    ) -> Result<Self, WindowError> {
        let vk: u16 = match button {
            MouseButton::Left => 0x01,
            MouseButton::Right => 0x02,
            MouseButton::Middle => 0x04,
        };
        let (window, thread) = (hwnd as usize, thread_of(hwnd));
        let turn = Turn::wait(thread).ok_or(WindowError::ButtonHeld(window as u64))?;
        // Read before `check`, which allows the window where it is now.
        // SAFETY: reads the relation of window handles.
        let display = display_of(unsafe { GetAncestor(hwnd, GA_ROOT) })?;
        let shown = Shown {
            window,
            thread,
            display,
            vk,
        };
        let (go, going) = channel::<Next>();
        let place = Arc::new(Mutex::new(Place::Shown(go)));
        let state = Self {
            place: Arc::clone(&place),
            shown,
            _turn: turn,
        };
        let Some(leave) = reserve(thread, Some(&place)) else {
            state.show_nothing();
            return Ok(state);
        };
        let (answer, answers) = channel();
        std::thread::spawn(move || {
            let mut kept = false;
            let start = {
                // Dropped last, after the thread has detached.
                let _leave = leave;
                let Some(attached) = Attached::to(window as HWND) else {
                    return;
                };
                let shows = answer.send(true).is_ok() && matches!(going.recv(), Ok(Next::Keep));
                if !shows || !shown.users_are_out() {
                    return;
                }
                let held = edit_key_state(&attached, |keys| keys[usize::from(vk)] |= 0x80);
                answer.send(held).ok();
                let start = Instant::now();
                if !shown.hold_attached(&place, &attached, &going, &mut kept, start) {
                    return;
                }
                start
            };
            while let Some((leave, attached, going)) =
                shown.watch_replaced(&place, || shown.lasts(kept, start))
            {
                let _leave = leave;
                let still_replaced =
                    shown.hold_attached(&place, &attached, &going, &mut kept, start);
                drop(attached);
                drop(_leave);
                if !still_replaced {
                    break;
                }
            }
        });
        if answers.recv_timeout(ACT_TIMEOUT).is_err() {
            state.show_nothing();
            return Ok(state);
        }
        check()?;
        state.keep();
        answers.recv_timeout(ACT_TIMEOUT).ok();
        Ok(state)
    }

    /// Give up the attachment, which has not shown the button.
    fn show_nothing(&self) {
        *self.place.lock() = Place::Ended;
    }

    /// Go on to the next stage: showing the button, then the press. False when the state has ended.
    pub(super) fn keep(&self) -> bool {
        matches!(&*self.place.lock(), Place::Shown(go) if go.send(Next::Keep).is_ok())
    }

    /// Show the button as up. The app may lose its mouse capture when the threads detach, so
    /// that comes only after it has read the release. False when the app may still see the
    /// button as held, which is then cleared as soon as Windows allows.
    pub(super) fn show_up(&self) -> bool {
        let mut place = self.place.lock();
        let cleared = match std::mem::replace(&mut *place, Place::Ended) {
            Place::Shown(go) | Place::Reattached(go) => {
                let (up, is_up) = channel();
                go.send(Next::Up(up)).ok();
                *place = Place::Up { _attached: go };
                is_up
            }
            Place::Replaced => self.shown.owe(),
            Place::Owed(cleared) => cleared,
            ended => {
                *place = ended;
                return true;
            }
        };
        drop(place);
        // An attachment that lasts longer waits for an app that hangs, which reads nothing.
        cleared.recv_timeout(ACTION_TIMEOUT) == Err(RecvTimeoutError::Disconnected)
    }
}

impl Drop for HeldState {
    /// Does not wait: Takeover drops this on the UI thread.
    fn drop(&mut self) {
        match std::mem::replace(&mut *self.place.lock(), Place::Ended) {
            Place::Shown(go) | Place::Reattached(go) => {
                go.send(Next::Up(channel().0)).ok();
            }
            Place::Replaced => {
                self.shown.owe();
            }
            Place::Up { .. } | Place::Owed(_) | Place::Ended => {}
        }
    }
}

#[cfg(test)]
mod front_tests;
#[cfg(test)]
pub(super) mod tests {
    use super::super::attach::act_attached;
    use super::super::attach::tests::{
        front_window, go_to, sharing, show, thread_is_free, with_front,
    };
    use super::*;
    use std::sync::mpsc::TryRecvError;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GWL_STYLE, HWND_MESSAGE, MoveWindow, SW_HIDE, SW_MINIMIZE,
        SW_SHOWNOACTIVATE, SetParent, SetWindowLongW, ShowWindow, WS_CHILD,
    };

    /// The threads for which Windows refuses to clear a button.
    pub(in super::super) static REFUSED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

    /// A window of this thread that shows.
    fn own_window() -> HWND {
        let hwnd = front_window();
        show(hwnd);
        hwnd
    }

    fn is_free(hwnd: HWND) -> bool {
        thread_is_free(thread_of(hwnd))
    }

    fn shown(hwnd: HWND) -> HeldState {
        let state = HeldState::of(hwnd, MouseButton::Left, || Ok(()));
        state.unwrap()
    }

    /// Whether the state still lasts after a press may no longer take, as the app sees it.
    fn lasts(kept: bool) -> bool {
        let hwnd = own_window();
        let state = shown(hwnd);
        if kept {
            assert!(state.keep());
        }
        std::thread::sleep(PENDING * 2);
        !is_free(hwnd)
    }

    #[test]
    fn a_shown_button_ends_when_the_user_goes_to_a_window_of_its_thread() {
        with_front(|| {
            // Before the press goes out, and while it holds the button. The pressed window
            // counts too.
            for (kept, itself) in [(false, false), (true, false), (true, true)] {
                let users = if itself { own_window() } else { front_window() };
                let pressed = if itself { users } else { own_window() };
                let state = shown(pressed);
                assert!(!kept || state.keep());
                std::thread::sleep(WATCH * 5);
                assert!(!is_free(pressed));
                let start = Instant::now();
                go_to(users, || is_free(pressed));
                assert!(start.elapsed() < PENDING / 2);
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(users) };
            }
        });
    }

    #[test]
    fn a_shown_button_ends_when_its_window_leaves_the_display_it_was_pressed_on() {
        let hwnd = own_window();
        let (thread, here) = (thread_of(hwnd), display_of(hwnd).unwrap());
        assert!(user_stays_out(hwnd, thread, here));
        let other = ScreenRect::new(here.x + 5000, here.y, here.width, here.height);
        assert!(!user_stays_out(hwnd, thread, other));
        // Mostly off every display, where the nearest one stays the same.
        // SAFETY: the window belongs to this thread.
        unsafe { MoveWindow(hwnd, here.x - 40, here.y, 50, 50, 0) };
        assert_eq!(display_of(hwnd).unwrap(), here);
        assert!(!user_stays_out(hwnd, thread, here));
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn a_shown_button_ends_with_its_control() {
        let (pressed, sibling) = (own_window(), own_window());
        let state = shown(pressed);
        assert!(state.keep());
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(pressed) };
        std::thread::sleep(WATCH * 5);
        assert!(thread_is_free(thread_of(sibling)));
        assert!(!state.keep());
    }

    #[test]
    fn a_shown_button_ends_when_its_control_no_longer_shows() {
        let hides = |hwnd| {
            // SAFETY: the window belongs to this thread.
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        };
        let minimizes = |hwnd| {
            // SAFETY: as above.
            unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        };
        for replaced in [false, true] {
            for nth in 0..4 {
                let (top, control) = (own_window(), own_window());
                // SAFETY: both windows belong to this thread.
                unsafe {
                    SetWindowLongW(control, GWL_STYLE, WS_CHILD.cast_signed());
                    SetParent(control, top);
                    ShowWindow(control, SW_SHOWNOACTIVATE);
                }
                let state = shown(control);
                assert!(state.keep());
                if replaced {
                    act_attached(control, ACT_TIMEOUT, |_| Ok(()), |_| Ok(()), |_| (), || ())
                        .unwrap();
                }
                let ended = || {
                    matches!(*state.place.lock(), Place::Owed(_) | Place::Ended)
                        || is_free(control) && !replaced
                };
                std::thread::sleep(WATCH * 5);
                assert!(!ended());
                match nth {
                    0 => hides(control),
                    1 => hides(top),
                    2 => minimizes(top),
                    // SAFETY: as above.
                    _ => unsafe {
                        SetParent(control, HWND_MESSAGE);
                    },
                }
                let start = Instant::now();
                while !ended() {
                    assert!(start.elapsed() < ACT_TIMEOUT, "{replaced} {nth}");
                    std::thread::sleep(WATCH);
                }
                drop(state);
                // SAFETY: as above.
                unsafe {
                    DestroyWindow(control);
                    DestroyWindow(top);
                }
            }
        }
    }

    #[test]
    fn a_shortcut_takes_the_place_of_a_shown_button() {
        let (first, second) = (own_window(), own_window());
        let state = shown(first);
        assert!(state.keep());
        let thread = thread_of(first);
        let count = move |_: Option<&Attached>| sharing(thread);
        let alone = act_attached(second, ACT_TIMEOUT, |_| Ok(()), |_| Ok(()), count, || ());
        assert_eq!(alone.unwrap(), 1);
        assert!(!state.keep());
    }

    #[test]
    fn windows_of_one_thread_hold_a_button_one_after_the_other() {
        let (first, second) = (own_window(), own_window());
        let state = shown(first);
        assert!(state.keep());
        let next = || HeldState::of(second, MouseButton::Left, || Ok(()));
        assert!(matches!(next(), Err(WindowError::ButtonHeld(_))));
        assert!(state.keep());
        // The one before may end just in time.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(ACT_TIMEOUT / 5);
                drop(state);
            });
            assert!(next().unwrap().keep());
        });
    }

    #[test]
    fn a_button_that_cannot_be_shown_still_keeps_other_windows_of_the_thread_from_one() {
        let (first, second) = (own_window(), own_window());
        let (end, ending) = channel::<()>();
        // Something else is attached for so long that the button cannot be shown.
        let busy = act_attached(
            first,
            Duration::from_millis(1),
            |_| Ok(()),
            |_| Ok(()),
            move |_| ending.recv().ok(),
            || (),
        );
        assert!(busy.is_err());
        let state = shown(first);
        assert!(!state.keep());
        end.send(()).unwrap();
        let next = || HeldState::of(second, MouseButton::Left, || Ok(()));
        assert!(matches!(next(), Err(WindowError::ButtonHeld(_))));
        drop(state);
        assert!(next().unwrap().keep());
    }

    #[test]
    fn a_button_stays_owed_until_windows_takes_the_change() {
        let window = own_window() as usize;
        let shown = Shown {
            window,
            thread: thread_of(window as HWND),
            display: ScreenRect::new(0, 0, 1, 1),
            vk: 0x01,
        };
        std::thread::spawn(move || {
            let attached = Attached::to(window as HWND).unwrap();
            let (clearing, cleared) = channel();
            OWED.lock().push(Owed {
                shown,
                _clearing: clearing,
            });
            attached.clear_owed(|_, _| false);
            assert_eq!(cleared.try_recv(), Err(TryRecvError::Empty));
            drop(attached);
            assert_eq!(cleared.try_recv(), Err(TryRecvError::Disconnected));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_refused_attachment_leaves_an_owed_button_for_the_next() {
        // SAFETY: argument-free query.
        let thread = unsafe { GetCurrentThreadId() };
        let (clearing, cleared) = channel();
        let shown = Shown {
            window: 0,
            thread,
            display: ScreenRect::new(0, 0, 1, 1),
            vk: 0x01,
        };
        OWED.lock().push(Owed {
            shown,
            _clearing: clearing,
        });
        // Windows attaches no thread to itself.
        assert!(Attached::to_thread(thread).is_none());
        assert_eq!(cleared.try_recv(), Err(TryRecvError::Empty));
        assert!(runs(thread));
        // SAFETY: argument-free query.
        let ended = std::thread::spawn(|| unsafe { GetCurrentThreadId() });
        let ended = ended.join().unwrap();
        assert!(!runs(ended));
        std::thread::spawn(move || drop(Attached::to_thread(thread)));
        assert_eq!(
            cleared.recv_timeout(ACT_TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_held_button_ends_by_itself_when_its_press_never_goes_out() {
        assert!(!lasts(false));
        assert!(lasts(true));
    }
}
