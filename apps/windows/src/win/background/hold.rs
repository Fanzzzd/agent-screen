//! The button held on each window, from its press to its release.
use super::Press;
use super::frame::wait_for_moves;
use super::front::UserFront;
use super::held_button::HeldState;
use super::held_in::{Ending, cancel_release, while_releasing};
use super::owner::Owners;
use super::pace::{Read, let_it_read_by};
use super::parts::{Edges, Part, Track};
use super::reach::process_of;
use super::scroll_bar::scroll_bar_message;
use super::win_impl::{ROOM, ask, post_by, send};
use crate::win::ccd::ScreenRect;
use crate::win::delivery::Began;
use crate::win::windows::{MouseButton, WindowError, pack_point_lparam};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SB_ENDSCROLL, WM_CANCELMODE, WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_RBUTTONUP,
};

/// How long an app gets to read a press before its button shows as up.
const CATCH_UP: Duration = Duration::from_millis(200);

/// What a held button does.
#[derive(Clone, Copy)]
pub(super) enum Hold {
    Client {
        window: usize,
        button: MouseButton,
    },
    Frame {
        window: usize,
        edges: Edges,
        from: ScreenRect,
        display: ScreenRect,
        area: ScreenRect,
        /// The size its app lets it have at least.
        least: (i32, i32),
        at: (i32, i32),
        /// The pointer has left the point of the press, so the release places the window.
        moved: bool,
    },
    Command {
        window: usize,
        part: Part,
        /// The part that was pressed, which also has to take the release.
        pressed: Part,
        /// The top-level window at the point of the press.
        over: usize,
        /// The point of the press.
        at: (i32, i32),
    },
    Thumb {
        window: usize,
        vertical: bool,
        track: Track,
        at: i32,
        start: i32,
        range: (i32, i32),
    },
    /// A part that acts when it is pressed.
    Done {
        window: usize,
    },
}

impl Hold {
    pub(super) const fn window(self) -> HWND {
        match self {
            Self::Client { window, .. }
            | Self::Frame { window, .. }
            | Self::Command { window, .. }
            | Self::Thumb { window, .. }
            | Self::Done { window } => window as HWND,
        }
    }
}

struct Held {
    press: Press,
    /// Not known until the press has arrived.
    hold: Option<(Hold, Owners)>,
    /// The app sees the button as held until this drops.
    state: State,
}

impl Held {
    fn owners(&self) -> Option<Owners> {
        self.hold.map(|(_, owners)| owners)
    }

    /// Refuse input once what the press holds is another window.
    fn check(&self, raw: u64) -> Result<(), WindowError> {
        self.owners().map_or(Ok(()), |owners| owners.check(raw))
    }
}

/// Whoever ends the press keeps the lock until the button shows as up.
type State = Arc<Mutex<Option<HeldState>>>;

/// Show the button as up before its release arrives, and as held to what the app has yet to
/// read until then.
/// Whether the app sees the button as up now.
fn show_up(owners: Option<Owners>, state: &State) -> bool {
    let state = state.lock();
    let (Some(state), Some(owners)) = (&*state, owners) else {
        return true;
    };
    let hwnd = owners.window();
    let by = Instant::now() + ROOM;
    while owners.hold()
        && let_it_read_by(hwnd, Instant::now() + CATCH_UP) == Read::No
        && Instant::now() < by
    {
        // An app that answers but reads no mark follows the pointer in a loop of its own.
        if ask(hwnd, WM_NULL, 0).is_some() {
            break;
        }
    }
    state.show_up()
}

static HOLDS: Mutex<BTreeMap<u64, Held>> = Mutex::new(BTreeMap::new());

/// One press on a window. A later press on the same window ends it, and what is left of this
/// one then changes nothing more.
#[derive(Clone, Copy)]
pub(super) struct Gesture {
    raw: u64,
    pub(super) press: Press,
}

impl Gesture {
    pub(super) fn new(raw: u64) -> Self {
        Self::of(raw, Press::next())
    }

    pub(super) const fn of(raw: u64, press: Press) -> Self {
        Self { raw, press }
    }

    /// End the press before, and tell whether there was one. Refused when a later one has begun.
    pub(super) fn begin(self) -> Result<bool, WindowError> {
        let held = Held {
            press: self.press,
            hold: None,
            state: State::default(),
        };
        let before = {
            let mut holds = HOLDS.lock();
            if holds.get(&self.raw).is_some_and(|h| h.press > self.press) {
                return Err(WindowError::MovedAway(self.raw));
            }
            holds.insert(self.raw, held)
        };
        if let Some(before) = &before {
            let_go(&Began::default(), self.raw, before);
        }
        Ok(before.is_some())
    }

    pub(super) fn ensure_current(self) -> Result<(), WindowError> {
        let holds = HOLDS.lock();
        let current = holds.get(&self.raw).is_some_and(|h| h.press == self.press);
        current
            .then_some(())
            .ok_or(WindowError::MovedAway(self.raw))
    }

    /// Record what the press holds, and whose it was before the press went out. A press that
    /// ended meanwhile lets go of it.
    pub(super) fn hold(
        self,
        began: &Began,
        (hold, owners): (Hold, Owners),
        state: Option<HeldState>,
    ) -> Result<(), WindowError> {
        let held = Held {
            press: self.press,
            hold: Some((hold, owners)),
            state: Arc::new(Mutex::new(state)),
        };
        let mut holds = HOLDS.lock();
        if let Some(current) = holds.get_mut(&self.raw).filter(|h| h.press == self.press) {
            *current = held;
            return Ok(());
        }
        drop(holds);
        let_go(began, self.raw, &held);
        Err(WindowError::MovedAway(self.raw))
    }

    /// Run `deliver`, which must not wait, unless the press has ended. A release comes after it.
    pub(super) fn while_held(
        self,
        deliver: impl FnOnce() -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        let holds = HOLDS.lock();
        let held = holds.get(&self.raw).filter(|h| h.press == self.press);
        held.ok_or(WindowError::MovedAway(self.raw))?
            .check(self.raw)?;
        deliver()
    }

    /// The pointer went to `to`. A press on a frame that it stays at moves nothing.
    pub(super) fn follow(self, to: (i32, i32)) {
        let mut holds = HOLDS.lock();
        let held = holds.get_mut(&self.raw).filter(|h| h.press == self.press);
        if let Some((Hold::Frame { at, moved, .. }, _)) = held.and_then(|h| h.hold.as_mut()) {
            *moved |= *at != to;
        }
    }

    fn holds(self) -> Option<(Hold, Owners)> {
        let holds = HOLDS.lock();
        holds
            .get(&self.raw)
            .filter(|h| h.press == self.press)
            .and_then(|h| h.hold)
    }

    pub(super) fn held(self) -> Option<Hold> {
        self.holds().map(|(hold, _)| hold)
    }

    pub(super) fn owners(self) -> Option<Owners> {
        self.holds().map(|(_, owners)| owners)
    }

    /// Run `start`, which must not wait, during `end`. A cancelled press starts nothing more,
    /// also once `end` has taken what it held.
    pub(super) fn while_releasing(
        self,
        start: impl FnOnce() -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        while_releasing(self.raw, self.press, start)
    }

    /// Show the button as up, which waits for the app. The press may be cancelled meanwhile.
    pub(super) fn show_up(self) -> Result<(), WindowError> {
        let shown = {
            let holds = HOLDS.lock();
            let held = holds.get(&self.raw).filter(|h| h.press == self.press);
            held.map(|held| (held.owners(), Arc::clone(&held.state)))
        };
        let up = shown.is_none_or(|(owners, state)| show_up(owners, &state));
        up.then_some(()).ok_or(WindowError::ButtonStuck(self.raw))
    }

    fn take(self) -> Option<(Held, Option<Ending>)> {
        let mut holds = HOLDS.lock();
        let held = holds.get(&self.raw).filter(|h| h.press == self.press)?;
        let ending = held
            .owners()
            .map(|owners| Ending::new(self.raw, self.press, owners));
        Some((holds.remove(&self.raw)?, ending))
    }

    /// End the press with `release`, which gets what it held, unless it had ended already. A
    /// release that does not arrive still lets go of the button.
    pub(super) fn end(
        self,
        began: &Began,
        release: impl FnOnce(Option<(Hold, Owners)>) -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        let (held, _ending) = self.take().ok_or(WindowError::MovedAway(self.raw))?;
        held.check(self.raw)
            .and_then(|()| release(held.hold))
            .inspect_err(|_| let_go(began, self.raw, &held))
    }

    /// Let go of the button without a click. A release that is under way starts nothing more.
    pub(super) fn cancel(self, began: &Began) {
        if let Some((held, _ending)) = self.take() {
            let_go(began, self.raw, &held);
        } else {
            cancel_release(self.raw, self.press);
        }
    }
}

fn let_go(began: &Began, raw: u64, held: &Held) {
    show_up(held.owners(), &held.state);
    let Some((hold, owners)) = held.hold else {
        return;
    };
    let (hwnd, messages) = match hold {
        Hold::Client { window, button } => {
            let outside = pack_point_lparam(-1, -1);
            let up = (up_message(button), 0, outside);
            (window as HWND, vec![(WM_CANCELMODE, 0, 0), up])
        }
        Hold::Thumb {
            window, vertical, ..
        } => {
            let (msg, wparam) = scroll_bar_message(vertical, SB_ENDSCROLL, 0);
            (window as HWND, vec![(msg, wparam, 0)])
        }
        Hold::Frame { window, .. } => {
            wait_for_moves(window as HWND, ROOM);
            return;
        }
        // The press has posted it all, and the app may not have read it.
        Hold::Done { window } => (window as HWND, Vec::new()),
        Hold::Command { .. } => return,
    };
    if !owners.hold() {
        return;
    }
    // The app may come to the front for the release, long after the press.
    let front = UserFront::for_release(raw);
    if let Ok(front) = &front {
        front.reaches(process_of(hwnd));
    }
    let by = Instant::now() + ROOM;
    let sent = messages.into_iter().try_for_each(|message| {
        // The app may close the control, and Windows give its number away, before each try.
        if post_by(hwnd, message, by, || owners.hold())? {
            began.set();
        }
        Ok::<_, WindowError>(())
    });
    if let Err(err) = sent {
        tracing::warn!(raw, %err, "windows: could not release a held button");
        return;
    }
    if owners.hold() {
        wait_until_read(raw, hwnd, by);
    }
}

/// Post the button-up of a press, and wait until the app has read it.
pub(super) fn release_client(
    began: &Began,
    raw: u64,
    hwnd: HWND,
    up: u32,
    at: LPARAM,
) -> Result<(), WindowError> {
    send(began, hwnd, up, 0, at)?;
    wait_until_read(raw, hwnd, Instant::now() + ROOM);
    Ok(())
}

/// Until the app has read a release, that release would end what the user does there next.
/// An app that hangs for longer holds up nothing more.
pub(super) fn wait_until_read(raw: u64, hwnd: HWND, by: Instant) {
    while !matches!(let_it_read_by(hwnd, by), Read::Yes | Read::Gone) {
        if Instant::now() >= by {
            tracing::warn!(raw, "windows: the app has not read a release yet");
            return;
        }
        std::thread::sleep(ROOM / 40);
    }
}

/// Let go of a button held on `raw` without a click, for a press nobody will release. A later
/// press on the window stays.
pub fn cancel_press(raw: u64, press: Press) {
    Gesture::of(raw, press).cancel(&Began::default());
}

pub(super) const fn up_message(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => WM_LBUTTONUP,
        MouseButton::Right => WM_RBUTTONUP,
        MouseButton::Middle => WM_MBUTTONUP,
    }
}

#[cfg(test)]
mod frame_tests;
#[cfg(test)]
pub(super) mod tests;
