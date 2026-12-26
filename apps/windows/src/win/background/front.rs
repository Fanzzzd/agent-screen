//! The window the user works in, kept in front while a control of another app acts.
use super::attach::{ACT_TIMEOUT, Attached, act_attached};
use super::parts::{ENTER, MOUSE_BUTTONS, may_have_switched, without_released};
use super::reach::process_of;
use crate::win::windows::{WindowError, read_class_name};
use parking_lot::Mutex;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOTOWNER, GetAncestor, GetCursorPos, GetForegroundWindow, GetShellWindow, IsWindow,
    SetForegroundWindow, WindowFromPoint,
};

mod loan;
pub(in crate::win) use loan::{FrontLoan, HeldInFront};

const STEP: Duration = Duration::from_millis(10);
/// How long an agent waits after its input, so the front is the user's when it goes on.
const SETTLE: Duration = Duration::from_millis(50);
/// An app may take a while to open a window, which then comes to the front.
const LINGER: Duration = Duration::from_secs(1);
/// How long a window takes to come to the front once the user asks for it.
const SWITCHING: Duration = Duration::from_secs(1);
/// Between two windows, none has the front for a moment. A window that was too busy to take
/// it leaves it that way.
const NOBODY: Duration = Duration::from_millis(100);
/// How long input waits for the window the user goes to, before it takes the desktop for the
/// place where they are.
const ARRIVING: Duration = Duration::from_millis(500);
/// How long an app may keep the front it took for a click, until the click has ended.
const CLICK: Duration = Duration::from_millis(100);
/// How long real input waits for background input to end.
const SETTLED: Duration = Duration::from_secs(3);

/// The window that gets input, which may be gone once the input arrives.
struct Acted {
    turn: u64,
    /// The app of the window, and those of the controls in it that took the input.
    apps: Vec<u32>,
    owner: usize,
    /// When it can no longer bring a window to the front. Not known while input is under way
    /// that always ends by itself.
    until: Option<Instant>,
    /// Until when a click under way keeps the front its app took.
    click: Option<Instant>,
    /// It was real input, which the next real input need not wait for.
    real: bool,
}

impl Acted {
    /// Keep watching until `end` at least. Input that is still under way sets its own end.
    fn linger(&mut self, end: Instant) {
        if let Some(until) = &mut self.until {
            *until = end.max(*until);
        }
    }

    /// Whether `front` came to the front because of the input: the acted window, a dialog of
    /// it, or any window of its app. Not when `user`, where the user works, is there too.
    fn brought(&self, front: HWND, user: HWND) -> bool {
        let app = process_of(front);
        let of_app = self.apps.contains(&app) && process_of(user) != app;
        let of_window = |hwnd| owner_of(hwnd) as usize == self.owner;
        of_window(front) && !of_window(user) || of_app
    }
}

fn owner_of(hwnd: HWND) -> HWND {
    // SAFETY: reads the relation of window handles.
    unsafe { GetAncestor(hwnd, GA_ROOTOWNER) }
}

fn front() -> HWND {
    // SAFETY: argument-free query.
    unsafe { GetForegroundWindow() }
}

fn desktop() -> HWND {
    // SAFETY: argument-free query.
    unsafe { GetShellWindow() }
}

/// Whether the user goes to other windows from here: the taskbar, the window switcher, the
/// desktop, Start or Search.
fn leads_elsewhere(hwnd: HWND) -> bool {
    let shell = process_of(desktop());
    match read_class_name(hwnd).as_str() {
        "CabinetWClass" => false,
        "Windows.UI.Core.CoreWindow" => true,
        _ => shell != 0 && process_of(hwnd) == shell,
    }
}

/// The window under the pointer.
fn pointed() -> HWND {
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: `at` is valid writable memory, and any point may be asked about.
    unsafe {
        GetCursorPos(&raw mut at);
        WindowFromPoint(at)
    }
}

/// What one thread watches while input is under way. Only it reads the keys, since that
/// clears the record of new presses.
struct Watch {
    turn: u64,
    /// The window the user works in.
    window: usize,
    input: Option<u32>,
    keys: Vec<i16>,
    /// When the user last did something that may bring another window to the front.
    switched: Option<Instant>,
    /// The same, without letting go of a key or button, which only ends what they did.
    began: Option<Instant>,
    /// The window that real input left in front while the user is on the way to another one,
    /// until they begin something new.
    lent: Option<usize>,
    /// The user is where they wanted to go, and has begun nothing new. Letting go of the
    /// button then only ends the click that led there.
    arrived: bool,
    /// The window the input brought to the front, as of the last look. The user did not go there.
    brought: Option<usize>,
    /// Since when no window has the front.
    nobody: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// The user works in the watched window, or just went to the one that is watched now.
    Kept,
    /// No input is under way any more.
    Over,
    /// The app that acts took the front from the user, or nobody has it (0).
    Lost(usize),
}

#[derive(Clone, Copy)]
enum Went {
    /// They are there, after what they did then.
    To(usize, Instant),
    /// No window has the front yet for what the user did then.
    OnTheWay(Instant),
}

struct Keeper {
    watch: Option<Watch>,
    acted: Vec<Acted>,
    /// Real input has the front, or waits for the input that acts now to settle.
    lent: bool,
    /// Real input has the front, so the watch pauses.
    taken: bool,
    /// Where the user went during real input.
    went: Option<Went>,
}

static KEEPER: Mutex<Keeper> = Mutex::new(Keeper {
    watch: None,
    acted: Vec::new(),
    lent: false,
    taken: false,
    went: None,
});
/// Held by the thread that gives the front back, until Windows has answered it.
static GIVING: Mutex<()> = Mutex::new(());
static TURNS: AtomicU64 = AtomicU64::new(0);

impl Watch {
    fn new(user: HWND) -> Self {
        Self {
            turn: TURNS.fetch_add(1, Ordering::Relaxed),
            window: user as usize,
            input: last_input(),
            keys: keys(),
            switched: None,
            began: None,
            lent: None,
            arrived: false,
            brought: None,
            nobody: None,
        }
    }

    /// See what the user did since the last time. A click in their own window may open another
    /// app, such as a browser. Windows gives an app behind it the front that soon only when the
    /// clicked one lets it. In Agent Screen's own window they work in the Viewer.
    fn note(&mut self, keys: Vec<i16>, front: HWND) {
        let user = self.window as HWND;
        let clicks =
            process_of(user) != std::process::id() || owner_of(pointed()) != owner_of(user);
        let mut before = self.keys.clone();
        let mut after = keys.clone();
        if self.brought.is_some() {
            // Enter went to the window that the input brought, and opens nothing for the user,
            // also when the app has opened the next window since.
            for keys in [&mut before, &mut after] {
                keys[ENTER] = 0;
            }
        }
        let (now, picks) = (Instant::now(), leads_elsewhere(user));
        if may_have_switched(&before, &after, clicks, picks) {
            self.switched = Some(now);
        }
        if may_have_switched(&without_released(&before, &after), &after, clicks, picks) {
            self.began = Some(now);
            (self.lent, self.arrived) = (None, false);
            let clicked = MOUSE_BUTTONS
                .iter()
                .any(|vk| before[*vk] >= 0 && after[*vk] != 0);
            if clicked && owner_of(pointed()) == owner_of(front) {
                // They work in it now.
                self.brought = None;
            }
        }
        self.keys = keys;
    }

    fn look(&mut self, acted: &[Acted], front: HWND) -> Seen {
        let user = self.window as HWND;
        let input = last_input();
        if input != self.input {
            self.input = input;
            self.note(keys(), front);
        }
        let recent = self
            .switched
            .is_some_and(|at| at.elapsed() < SWITCHING && self.lent != Some(front as usize));
        if front.is_null() {
            let since = *self.nobody.get_or_insert_with(Instant::now);
            // On the desktop nothing is lost, and a busy window may yet take the front.
            let lost = !recent && since.elapsed() > NOBODY && user != desktop();
            return if lost { Seen::Lost(0) } else { Seen::Kept };
        }
        self.nobody = None;
        self.lent = self.lent.filter(|lent| *lent == front as usize);
        if front == user {
            self.brought = None;
            return Seen::Kept;
        }
        // SAFETY: `IsWindow` accepts any value.
        let closed = unsafe { IsWindow(user) } == 0;
        let chosen = recent && !self.arrived;
        self.brought = self.brought.filter(|brought| *brought == front as usize);
        let brought = !closed && acted.iter().any(|acted| acted.brought(front, user));
        if brought && !chosen {
            self.brought = Some(front as usize);
            Seen::Lost(front as usize)
        } else if brought && self.brought.is_some() {
            // It was there before the user did something, so they may be on the way elsewhere.
            Seen::Kept
        } else {
            self.window = front as usize;
            if !leads_elsewhere(front) {
                (self.switched, self.arrived) = (None, true);
            }
            Seen::Kept
        }
    }
}

impl Keeper {
    /// Whether input is under way, or was until a moment ago.
    fn acting(&mut self) -> bool {
        let now = Instant::now();
        self.acted.retain(|a| a.until.is_none_or(|end| now < end));
        !self.acted.is_empty()
    }

    /// Where the user works. Null while no window has the front, which it may take `waited`
    /// time to get.
    fn user(&self, waited: Duration) -> HWND {
        if let Some(watch) = &self.watch {
            return watch.window as HWND;
        }
        let front = front();
        if front.is_null() && waited > ARRIVING {
            return desktop();
        }
        front
    }

    /// Keep `user` in front while `acted` may bring another window there.
    fn protect(&mut self, user: HWND, acted: Acted) {
        self.acted.push(acted);
        if self.watch.is_none() {
            let watch = Watch::new(user);
            let turn = watch.turn;
            self.watch = Some(watch);
            std::thread::spawn(move || keep_watch(turn));
        }
    }

    /// Let the app that the input `turn` acts in keep the front it takes, until `end`.
    fn click(&mut self, turn: u64, end: Option<Instant>) {
        for acted in self.acted.iter_mut().filter(|a| a.turn == turn) {
            acted.click = end;
        }
    }

    /// Look once for the watch `turn`, which follows the user from window to window until no
    /// input is under way.
    fn look(&mut self, turn: u64, front: HWND) -> Option<(usize, Seen)> {
        if self.taken {
            let current = self.watch.as_ref().filter(|w| w.turn == turn)?;
            return Some((current.window, Seen::Kept));
        }
        let acting = self.acting();
        let current = self.watch.as_mut().filter(|w| w.turn == turn)?;
        let seen = if acting {
            current.look(&self.acted, front)
        } else {
            Seen::Over
        };
        if seen == Seen::Kept && current.brought.is_some() {
            // When the user goes nowhere, their window has yet to get the front back.
            for acted in &mut self.acted {
                acted.linger(Instant::now() + SWITCHING);
            }
        }
        if let Seen::Lost(taker) = seen {
            let (taker, user, now) = (taker as HWND, current.window as HWND, Instant::now());
            let clicks = |acted: &Acted| acted.click.is_some_and(|end| now < end);
            if !taker.is_null()
                && self
                    .acted
                    .iter()
                    .any(|a| clicks(a) && a.brought(taker, user))
            {
                return Some((current.window, Seen::Kept));
            }
        }
        let window = current.window;
        if seen == Seen::Over {
            self.watch = None;
        }
        Some((window, seen))
    }
}

fn look(turn: u64) -> Option<(usize, Seen)> {
    KEEPER.lock().look(turn, front())
}

fn keep_watch(turn: u64) {
    while let Some((window, seen)) = look(turn) {
        match seen {
            Seen::Over => return,
            Seen::Kept => {}
            Seen::Lost(taker) => {
                let still = move || look(turn) == Some((window, Seen::Lost(taker)));
                let check = |_| {
                    still()
                        .then_some(())
                        .ok_or(WindowError::AppInFront(taker as u64))
                };
                // Windows lets only the front app give the front away.
                let give = move |_: Option<&Attached>| {
                    let giving = GIVING.try_lock();
                    // SAFETY: activates the window that was in front a moment ago.
                    giving.is_some()
                        && still()
                        && unsafe { SetForegroundWindow(window as HWND) } != 0
                };
                let through = if taker == 0 { window } else { taker };
                let given =
                    act_attached(through as HWND, ACT_TIMEOUT, check, |_| Ok(()), give, || ());
                tracing::debug!(?given, "windows: gave the front back to the user's window");
            }
        }
        std::thread::sleep(STEP);
    }
}

/// A click between its press and its release. An app that comes to the front for the press
/// drops the click when it loses the front before the release, so it goes back right after.
pub(in crate::win) struct Click(u64);

impl Drop for Click {
    fn drop(&mut self) {
        KEEPER.lock().click(self.0, None);
    }
}

/// Keeps the user's window in front of `raw` and the windows it opens, unless the user
/// switches to them. It starts before the input, and goes on for a moment after this drops.
pub(in crate::win) struct UserFront {
    turn: u64,
}

impl UserFront {
    /// `within` is how long the input may act, unless it always ends by itself. Refused
    /// while real input has the front, which this input could take away.
    pub(in crate::win) fn guard(raw: u64, within: Option<Duration>) -> Result<Self, WindowError> {
        Self::begin(raw, within, false)
    }

    /// For letting go of a button, which cannot wait for real input to end. The loan then
    /// keeps the user's window from this app as well.
    pub(super) fn for_release(raw: u64) -> Result<Self, WindowError> {
        Self::begin(raw, None, true)
    }

    fn begin(raw: u64, within: Option<Duration>, during_loan: bool) -> Result<Self, WindowError> {
        let hwnd = usize::try_from(raw).unwrap_or(0) as HWND;
        let start = Instant::now();
        let (mut keeper, user) = loop {
            let mut keeper = KEEPER.lock();
            if keeper.lent && !during_loan {
                return Err(WindowError::FrontLent(raw));
            }
            // Drops what has ended.
            keeper.acting();
            let waited = start.elapsed();
            let user = keeper.user(waited);
            if !user.is_null() {
                break (keeper, user);
            }
            drop(keeper);
            if waited > SETTLED {
                return Err(WindowError::ForegroundDenied(raw));
            }
            std::thread::sleep(STEP);
        };
        let turn = TURNS.fetch_add(1, Ordering::Relaxed);
        let acted = Acted {
            turn,
            apps: vec![process_of(hwnd)],
            owner: owner_of(hwnd) as usize,
            until: within.map(|limit| Instant::now() + limit),
            click: None,
            real: false,
        };
        keeper.protect(user, acted);
        Ok(Self { turn })
    }

    /// Replace how long the input may act: `None` while it holds a button, which always comes
    /// up by itself, however late.
    pub(in crate::win) fn limit(&self, within: Option<Duration>) {
        let mut keeper = KEEPER.lock();
        for acted in keeper.acted.iter_mut().filter(|a| a.turn == self.turn) {
            acted.until = within.map(|limit| Instant::now() + limit);
        }
    }

    /// The input clicks from now until the returned value drops.
    pub(in crate::win) fn click(&self) -> Click {
        KEEPER.lock().click(self.turn, Some(Instant::now() + CLICK));
        Click(self.turn)
    }

    /// A control of `app`, which shows itself in the window, takes the input. That app may
    /// open a window of its own.
    pub(in crate::win) fn reaches(&self, app: u32) {
        let mut keeper = KEEPER.lock();
        for acted in keeper.acted.iter_mut().filter(|a| a.turn == self.turn) {
            if !acted.apps.contains(&app) {
                acted.apps.push(app);
            }
        }
    }
}

impl Drop for UserFront {
    fn drop(&mut self) {
        let waits = {
            let mut keeper = KEEPER.lock();
            for acted in keeper.acted.iter_mut().filter(|a| a.turn == self.turn) {
                acted.until = Some(Instant::now() + LINGER);
            }
            keeper.acting();
            let window = keeper.watch.as_ref().map(|watch| watch.window as HWND);
            // The user of the Viewer goes on right away.
            window.is_some_and(|window| process_of(window) != std::process::id())
        };
        if waits {
            std::thread::sleep(SETTLE);
        }
    }
}

/// The state of every key and mouse button. Reading it clears the record of new presses.
fn keys() -> Vec<i16> {
    // SAFETY: reads the state of one key.
    (0..=0xFE)
        .map(|vk| unsafe { GetAsyncKeyState(vk) })
        .collect()
}

/// When the user last used the keyboard or pointer.
fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).unwrap_or(0),
        dwTime: 0,
    };
    // SAFETY: `info` is valid writable memory, sized as the API requires.
    (unsafe { GetLastInputInfo(&raw mut info) } != 0).then_some(info.dwTime)
}

#[cfg(test)]
mod tests {
    use super::super::attach::tests::{front_window, go_to, with_front};
    use super::super::hold::tests::answer_sent;
    use super::super::{PostedInput, post_input};
    use super::*;
    use crate::win::windows::MouseButton;
    use std::ptr::null;
    use std::sync::mpsc::channel;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    #[test]
    fn an_app_keeps_the_front_it_took_until_the_click_ends() {
        with_front(|| {
            let (users, target) = (front_window(), front_window());
            let watch = Watch::new(users);
            let turn = watch.turn;
            let later = Some(Instant::now() + SETTLED);
            let mut keeper = Keeper {
                watch: Some(watch),
                acted: vec![Acted {
                    turn: 0,
                    apps: Vec::new(),
                    owner: target as usize,
                    until: None,
                    click: later,
                    real: false,
                }],
                lent: false,
                taken: false,
                went: None,
            };
            go_to(target, || front() == target);
            let window = users as usize;
            assert!(keeper.look(turn, front()) == Some((window, Seen::Kept)));
            // A click on another app, such as one on another display, changes nothing.
            keeper.acted[0].click = None;
            keeper.acted.push(Acted {
                turn: 0,
                apps: Vec::new(),
                owner: 0,
                until: None,
                click: later,
                real: false,
            });
            let lost = Seen::Lost(target as usize);
            go_to(target, || {
                keeper
                    .look(turn, front())
                    .is_some_and(|(_, seen)| seen == lost)
            });
            for hwnd in [users, target] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }

    #[test]
    fn a_link_the_user_opens_brings_the_app_that_acts_to_the_front() {
        const LEFT: usize = 0x01;
        with_front(|| {
            // The window of another app that the user works in, the desktop for want of one.
            let (users, target) = (desktop(), front_window());
            for clicked in [false, true] {
                let mut watch = Watch::new(users);
                let acted = Acted {
                    turn: 0,
                    apps: vec![process_of(target)],
                    owner: target as usize,
                    until: None,
                    click: None,
                    real: false,
                };
                go_to(target, || front() == target);
                let mut keys = vec![0; 0xFF];
                watch.keys.clone_from(&keys);
                keys[LEFT] = i16::from(clicked);
                watch.note(keys, null_mut());
                let seen = watch.look(&[acted], front());
                if clicked {
                    assert!(seen == Seen::Kept && watch.window == target as usize);
                } else {
                    assert!(seen == Seen::Lost(target as usize));
                }
            }
            // SAFETY: the window belongs to this thread.
            unsafe { DestroyWindow(target) };
        });
    }

    #[test]
    fn the_end_of_the_click_that_led_somewhere_brings_no_window_of_the_app_that_acts() {
        const LEFT: usize = 0x01;
        with_front(|| {
            // The user goes from a window of the app that acts to that of another app.
            let (other, target) = (desktop(), front_window());
            for clicks_again in [false, true] {
                let acted = [Acted {
                    turn: 0,
                    apps: vec![process_of(target)],
                    owner: target as usize,
                    until: None,
                    click: None,
                    real: false,
                }];
                let mut watch = Watch::new(other);
                watch.arrived = true;
                let up = vec![0; 0xFF];
                let mut down = up.clone();
                down[LEFT] = i16::MIN;
                watch.keys.clone_from(&down);
                watch.note(up, null_mut());
                if clicks_again {
                    watch.note(down, null_mut());
                }
                let seen = watch.look(&acted, target);
                let kept = if clicks_again {
                    Seen::Kept
                } else {
                    Seen::Lost(target as usize)
                };
                assert!(seen == kept);
            }
            // SAFETY: the window belongs to this thread.
            unsafe { DestroyWindow(target) };
        });
    }

    #[test]
    fn what_the_user_does_after_an_app_took_the_front_does_not_take_them_there() {
        const LEFT: usize = 0x01;
        with_front(|| {
            let (users, target) = (desktop(), front_window());
            // Enter opens nothing, and a click may lead to a window that has yet to come.
            for (key, on_the_way) in [(ENTER, false), (LEFT, true)] {
                let mut keeper = Keeper {
                    watch: Some(Watch::new(users)),
                    acted: vec![Acted {
                        turn: 0,
                        apps: vec![process_of(target)],
                        owner: target as usize,
                        until: Some(Instant::now() + STEP * 2),
                        click: Some(Instant::now() + CLICK),
                        real: false,
                    }],
                    lent: false,
                    taken: false,
                    went: None,
                };
                let turn = keeper.watch.as_ref().unwrap().turn;
                let there = users as usize;
                assert!(keeper.look(turn, target) == Some((there, Seen::Kept)));
                keeper.acted[0].click = None;
                let watch = keeper.watch.as_mut().unwrap();
                let mut keys = vec![0; 0xFF];
                watch.keys.clone_from(&keys);
                keys[key] = i16::MIN;
                watch.note(keys, target);
                let lost = Seen::Lost(target as usize);
                let now = if on_the_way { Seen::Kept } else { lost };
                assert!(keeper.look(turn, target) == Some((there, now)));
                // The user went nowhere.
                let start = Instant::now();
                while keeper.look(turn, target) != Some((there, lost)) {
                    assert!(start.elapsed() < SWITCHING * 2);
                    std::thread::sleep(NOBODY * 3); // As on a busy system.
                }
            }
            // SAFETY: the window belongs to this thread.
            unsafe { DestroyWindow(target) };
        });
    }

    #[test]
    fn a_click_may_keep_the_front_from_its_press_on() {
        const SS_NOTIFY: u32 = 0x0100;
        with_front(|| {
            let (made, window) = channel();
            let (tell, told) = channel();
            std::thread::spawn(move || {
                let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
                let style = WS_POPUP | WS_VISIBLE | SS_NOTIFY;
                let over = WS_EX_NOACTIVATE | WS_EX_TOPMOST;
                let none = null_mut();
                // SAFETY: the class name is nul-terminated and outlives the call, and `msg` is
                // valid writable memory.
                unsafe {
                    let hwnd = CreateWindowExW(
                        over,
                        class.as_ptr(),
                        null(),
                        style,
                        300,
                        300,
                        50,
                        50,
                        none,
                        none,
                        none,
                        null(),
                    );
                    made.send(hwnd as usize).unwrap();
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&raw mut msg, null_mut(), 0, 0) > 0 {
                        match msg.message {
                            // Slow to take the pointer in.
                            WM_MOUSEMOVE => std::thread::sleep(CLICK * 2),
                            WM_LBUTTONDOWN => {
                                let now = Instant::now();
                                let keeper = KEEPER.lock();
                                let ends = keeper.acted.iter().filter_map(|a| a.click);
                                tell.send(ends.max().is_some_and(|end| end > now)).unwrap();
                            }
                            WM_LBUTTONUP => {
                                DestroyWindow(hwnd);
                                return;
                            }
                            _ => {
                                DispatchMessageW(&raw const msg);
                            }
                        }
                    }
                }
            });
            let users = front_window();
            go_to(users, || front() == users);
            let click = PostedInput::Click {
                at: (325, 325),
                button: MouseButton::Left,
                count: 1,
            };
            post_input(window.recv().unwrap() as u64, &click, &|_| Ok(())).unwrap();
            assert_eq!(told.recv(), Ok(true));
            // The watch over this window ends before the window does.
            while KEEPER.lock().acting() {
                answer_sent();
                std::thread::sleep(STEP);
            }
            // SAFETY: the window belongs to this thread.
            unsafe { DestroyWindow(users) };
        });
    }

    #[test]
    fn a_click_allows_the_front_only_to_its_own_input() {
        // Both act in the same window, where each reached another embedded app.
        let acted = |turn| Acted {
            turn,
            apps: vec![u32::try_from(turn).unwrap()],
            owner: 7,
            until: None,
            click: None,
            real: false,
        };
        let mut keeper = Keeper {
            watch: None,
            acted: vec![acted(1), acted(2)],
            lent: false,
            taken: false,
            went: None,
        };
        let clicks = |keeper: &Keeper| {
            let acted = keeper.acted.iter();
            acted.map(|acted| acted.click.is_some()).collect::<Vec<_>>()
        };
        keeper.click(2, Some(Instant::now() + CLICK));
        assert_eq!(clicks(&keeper), [false, true]);
        keeper.click(2, None);
        assert_eq!(clicks(&keeper), [false, false]);
    }

    #[test]
    fn the_end_of_a_loan_does_not_end_a_release_under_way() {
        let end = Instant::now() + LINGER;
        let ends = |until| {
            let mut acted = Acted {
                turn: 0,
                apps: Vec::new(),
                owner: 0,
                until,
                click: None,
                real: false,
            };
            acted.linger(end);
            acted.until
        };
        assert_eq!(ends(None), None);
        assert_eq!(ends(Some(Instant::now())), Some(end));
        assert_eq!(ends(Some(end + LINGER)), Some(end + LINGER));
    }
}
