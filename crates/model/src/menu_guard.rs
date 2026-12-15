//! An agent's pop-up menu takes the user's keyboard. A menu an agent's
//! right-click or press opens in an app on its Agent Display runs a modal
//! tracking loop, and macOS sends that app the user's keys while it
//! tracks, though another app is in front. In a 10-agent benchmark an
//! agent right-clicked in Finder while the user typed code into Cursor:
//! Cursor lost what the user typed, the keys chose items of Finder's menu
//! by their letters and Return, and Finder's Get Info and View Options
//! windows opened on the user's screen. Finder then came to the front and
//! kept it for minutes.
//!
//! So while such a menu is open and the user's front app is another one,
//! the user's input for their app is held (`key_hold`). At the user's
//! first key, modifier tap or press, Agent Screen closes the agents'
//! open menus, as macOS would close one at the user's click, and sends
//! the held input on to the user's app. A menu the agent closes itself,
//! by a choice or Escape, ends the hold with nothing held.
//!
//! One guard watches every app an agent's input may have opened a menu
//! in, and one hold of its serves them all, so two agents' menus never
//! end each other's guard. While it can't hold, as when Agent Screen or
//! the menu's own app is in front or another hold is going on, it keeps
//! watching the open menus and holds again as soon as it may. The hold
//! yields: a front hold's or a launch's (#469, #110) takes it over with
//! what it held, and the guard holds again once that one ends. The
//! user's input any hold takes meanwhile still closes the menus. A move
//! of the user's front app to another app ends the hold, and the guard
//! holds that app's input instead: an agent's app taking the front for a
//! moment and a Space swipe of the user's look the same, and either way
//! the menu takes the new front app's keys.

use core::time::Duration;

/// How long after the agent's last input to an app a menu it opened may
/// take to show.
pub const OPENS_WITHIN: Duration = Duration::from_millis(1500);

/// How often the guard looks at its hold, the front app and the user's
/// input.
pub const LOOK_EVERY: Duration = Duration::from_millis(40);

/// How often the guard lists the windows on screen for open menus, a
/// costlier look, except while it waits for the menus it closed to go.
pub const LIST_EVERY: Duration = Duration::from_millis(160);

/// How long the guard gives all menus to close, including accessibility
/// calls and retries. A menu still present at the deadline can take keys.
pub const CLOSE_WAIT: Duration = Duration::from_millis(600);

/// The longest the guard watches a menu, from its opening. An agent may
/// think for a minute or more with its menu open, and holding costs the
/// user nothing until they type, when the menu closes anyway; so this
/// only ends a guard whose agent has gone. The menu is closed then too,
/// as the user's next key would only reach it.
pub const GUARD_MAX: Duration = Duration::from_mins(10);

/// `WindowServer` can keep the opaque window for one more frame after
/// the app accepts cancellation. Check it sooner than an idle menu.
pub fn close_poll(waited: Duration, accepted: bool) -> Duration {
    let poll = if accepted { LOOK_EVERY / 2 } else { LOOK_EVERY };
    poll.min(CLOSE_WAIT.saturating_sub(waited))
}

/// The state belongs to a specific menu window. Don't resend a
/// successful cancellation on every poll. After a timeout, protect
/// the next input once more in case the app has just recovered. An
/// unresponsive window must not swallow all subsequent typing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Dismissal {
    accepted: bool,
    retried: bool,
}

impl Dismissal {
    pub fn pending(self) -> bool {
        !self.accepted
    }

    pub fn accept(&mut self) {
        self.accepted = true;
    }

    pub fn rearm(&mut self, age: Duration) -> bool {
        if self.retried || age >= GUARD_MAX {
            return false;
        }
        self.accepted = false;
        self.retried = true;
        true
    }
}

/// Whether the guard still looks for a menu, `since_last` after the
/// agent's last input to the app. Each input moves the time on, so a
/// right-click soon after a left-click gets its full `OPENS_WITHIN`.
pub fn looking(since_last: Duration) -> bool {
    since_last < OPENS_WITHIN
}

/// Whether the guard still watches an app: while the agent's last input
/// may open a menu, and while one of the app's menus is open, whether or
/// not the guard can hold for it. `GUARD_MAX` bounds an open one.
pub fn watching(since_last: Duration, menu_open: bool) -> bool {
    menu_open || looking(since_last)
}

/// Whether the guard keeps watching an app whose menu stayed open past
/// the close: only when the agent's last input to it came after the
/// close began, `last` and `close_started`, as that input may open a
/// new menu.
pub fn watch_after_timeout<T: Ord + Copy>(stayed: bool, last: T, close_started: T) -> bool {
    !stayed || last > close_started
}

/// Whether the guard closes a menu open `since_open` for `why`: every
/// menu for the user's input, only an expired one for the time limit.
pub fn closes(why: Why, since_open: Duration) -> bool {
    match why {
        Why::UserInput => true,
        Why::Limit => since_open >= GUARD_MAX,
    }
}

/// An agent's menu open on an Agent Display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Menu {
    pub app: i32,
    /// Since the guard first saw it open.
    pub since_open: Duration,
}

/// The user's front app whose input the guard may hold while `menus` are
/// open: any app but Agent Screen itself (`own`), whose Viewer sends its
/// own keys to the display, and the menus' apps, where the user's input
/// goes as they mean it to. None while it may hold none.
pub fn guards(menus: &[Menu], front: Option<i32>, own: i32) -> Option<i32> {
    front.filter(|&f| f != own && menus.iter().all(|m| m.app != f))
}

/// The longest a press waits for its menu to show (`opening_wait`): as
/// long as the guard gives menus to close, the bound on holding the
/// user's keys already accepted there. On a loaded Mac Finder listed its
/// menu about 490 ms after the right click, past the 160 ms wait, and
/// three of the user's keys went into it (VM benchmark r28).
pub const OPENING_MAX: Duration = CLOSE_WAIT;

/// How long a press waits for its menu, given `slowest`, the longest
/// delay the guard measured since the press: a window list that took
/// long, or a look that came late. An idle Mac waits one list interval;
/// each millisecond of delay adds five, as an app the load slows shows
/// its menu late by several times what the guard sees, up to
/// `OPENING_MAX`.
pub fn opening_wait(slowest: Duration) -> Duration {
    LIST_EVERY
        .saturating_add(slowest.saturating_mul(5))
        .min(OPENING_MAX)
}

/// A right click or menu button can start tracking before the first
/// window snapshot sees the menu. Keep the user's input count from
/// before that action so the first such key still closes the menu.
#[derive(Clone, Copy, Debug)]
pub struct Opening {
    /// The app the press went to: only its menu ends the wait.
    pub app: i32,
    pub front: i32,
    pub input_from: u64,
    /// The longest delay the guard measured since the press
    /// (`opening_wait`).
    pub slowest: Duration,
}

impl Opening {
    pub fn new(app: i32, front: Option<i32>, own: i32, input_from: u64) -> Option<Self> {
        let menu = Menu {
            app,
            since_open: Duration::ZERO,
        };
        let front = guards(&[menu], front, own)?;
        Some(Self {
            app,
            front,
            input_from,
            slowest: Duration::ZERO,
        })
    }

    /// The guard measured a delay of `d`: a slow list or a late look.
    pub fn note_delay(&mut self, d: Duration) {
        self.slowest = self.slowest.max(d);
    }

    /// A click may do nothing. With no menu of the press's app in the
    /// first fresh poll after `opening_wait`, let the normal watch
    /// continue unheld. Another app's menu, as one closing, doesn't end
    /// the wait.
    pub fn waiting(self, waited: Duration, front: Option<i32>, open: &[i32]) -> bool {
        !open.contains(&self.app)
            && front.is_none_or(|f| f == self.front)
            && waited < opening_wait(self.slowest)
    }
}

/// What a quick accessibility read says about the control a click hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opener {
    /// A menu button or another control that opens a menu.
    Menu,
    /// A control that opens none, or no element there.
    NotMenu,
    /// The hit test or role read failed or ran out of time.
    Unknown,
}

/// Whether a click on a control the read found `opener` starts the short
/// opening hold. A read that failed can't rule a menu out: a slow app is
/// just where a menu shows late.
pub fn guards_click(opener: Opener) -> bool {
    opener != Opener::NotMenu
}

/// The guard's own hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// None: not started, ended, or taken over by another hold.
    None,
    /// Holding the input of the user's front app `front`.
    Holding { front: i32 },
}

/// What the guard sees on one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look<'a> {
    /// The agents' menus open now, of the apps it watches.
    pub menus: &'a [Menu],
    /// The user's front app now.
    pub front: Option<i32>,
    /// Agent Screen's own pid.
    pub own: i32,
    pub hold: Hold,
    /// Another hold goes on, a front hold's or a launch's, which a
    /// yielding hold can't start beside.
    pub other_hold: bool,
    /// A hold, the guard's or another, took a key down, a modifier tap or
    /// a press of the user's since the menus opened.
    pub user_input: bool,
    /// Since the guard asked the menus to close, once it has.
    pub since_close: Option<Duration>,
    /// A press that may open a menu still waits for its first listing
    /// (`Opening::waiting`). Its own hold may not have started beside the
    /// guard's, so the guard's hold must cover it.
    pub opening: bool,
    /// What the guard closes the menus for, once it asked (`closes`).
    pub closing: Why,
}

/// Why the guard closes the agents' menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The user typed or pressed.
    UserInput,
    /// A menu was open `GUARD_MAX`.
    Limit,
}

/// Why the guard's hold ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The menus closed without the user: the agents chose or escaped.
    MenuClosed,
    /// The user brought a menu's app to the front: their input goes
    /// there, as they mean it to.
    UserInApp,
    /// The user's front app changed, to Agent Screen or another app: the
    /// guard holds that app's input next, where it may.
    FrontMoved,
    /// The guard closed the menus, and they went.
    Closed,
    /// A menu stayed past `CLOSE_WAIT`. Drop held key downs so they
    /// cannot choose items in the agent's menu.
    CloseTimedOut,
    /// No window it closed was a menu: `AXCancel` found no `AXMenu` in any,
    /// as in a window the app draws at the menu level. The input goes on
    /// at once, rather than after `CLOSE_WAIT`, and the guard leaves those
    /// windows until they go.
    NotMenu,
}

impl End {
    /// Both a menu that outlasts the close deadline and a guard that
    /// stalls past the hold's own backstop must avoid replaying keys.
    pub fn hold_end(self) -> crate::key_hold::End {
        match self {
            Self::CloseTimedOut => crate::key_hold::End::TimedOut,
            Self::MenuClosed
            | Self::UserInApp
            | Self::FrontMoved
            | Self::Closed
            | Self::NotMenu => crate::key_hold::End::HandedBack,
        }
    }
}

/// The guard's next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Look again.
    Keep,
    /// Hold the input of the user's front app. Where that can't start, as
    /// when the key hold's tap is missing, the guard tries again on its
    /// next look.
    Hold(i32),
    /// Close every open menu of the agents', then wait for them to go.
    Close(Why),
    /// End the hold, if any. Look again at once, as the guard may
    /// hold for a new front app.
    Release(End),
    /// The menus went, but a press may be opening another: keep holding,
    /// and stop waiting on the close (`after_close`).
    KeepForOpening,
}

/// What follows the menus' end `end`, the guard `holding` the user's
/// input, while a press may be `opening` another menu. Agent B's right
/// click while agent A's menu closes may have no hold of its own: the
/// guard's own hold refused it. Releasing then would replay the user's
/// keys into B's menu once it shows. The same holds for a menu the close
/// left open, younger than the time limit (`others`). A menu that stayed
/// open still ends the hold: its keys are dropped anyway.
pub fn after_close(end: End, holding: bool, opening: bool, others: bool) -> Step {
    let gone = matches!(end, End::MenuClosed | End::Closed | End::NotMenu);
    if gone && holding && (opening || others) {
        Step::KeepForOpening
    } else {
        Step::Release(end)
    }
}

/// The guard's step after look `l`.
pub fn step(l: Look<'_>) -> Step {
    let holding = matches!(l.hold, Hold::Holding { .. });
    if let Some(asked) = l.since_close {
        let closing = l
            .menus
            .iter()
            .filter(|m| closes(l.closing, m.since_open))
            .count();
        let others = closing < l.menus.len();
        return match (closing == 0, asked >= CLOSE_WAIT) {
            (true, _) => after_close(End::Closed, holding, l.opening, others),
            (false, true) => Step::Release(End::CloseTimedOut),
            (false, false) => Step::Keep,
        };
    }
    if l.menus.is_empty() {
        return if holding {
            match after_close(End::MenuClosed, holding, l.opening, false) {
                // No close to stop waiting on: look again.
                Step::KeepForOpening => Step::Keep,
                release => release,
            }
        } else {
            Step::Keep
        };
    }
    if l.user_input {
        return Step::Close(Why::UserInput);
    }
    if l.menus.iter().any(|m| m.since_open >= GUARD_MAX) {
        return Step::Close(Why::Limit);
    }
    match (l.hold, l.front) {
        (Hold::Holding { .. }, None) => Step::Keep,
        (Hold::Holding { .. }, Some(f)) if l.menus.iter().any(|m| m.app == f) => {
            Step::Release(End::UserInApp)
        }
        (Hold::Holding { front }, Some(f)) if f == front => Step::Keep,
        (Hold::Holding { .. }, Some(_)) => Step::Release(End::FrontMoved),
        (Hold::None, _) if l.other_hold => Step::Keep,
        (Hold::None, _) => guards(l.menus, l.front, l.own).map_or(Step::Keep, Step::Hold),
    }
}

#[cfg(test)]
mod tests;
