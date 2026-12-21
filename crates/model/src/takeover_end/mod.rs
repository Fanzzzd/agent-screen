//! When a Takeover may be over without the user's hand-back (ADR 0027).
//!
//! The user often finishes the step an agent asked for, then collapses the
//! Viewer or walks away without pressing Let … Continue. When they collapse
//! it or switch it away, Agent Screen asks them at once with a Control
//! Request of its own. A Done Signal tells the agent's wait that the user
//! may be done; it is never a hand-back by itself. The agent looks, and
//! only when it sees its step done may it end the Takeover itself, on the
//! signal it heard, and never while the user holds a press or touched the
//! display in the last `RESUME_GUARD`.
//!
//! One [`Watch`] per Takeover owns the whole of it. The app and the MCP
//! server report what happened and read what it decides:
//!
//! - Issue. The user collapsed the Viewer, or switched it to another
//!   display, since their last input on this display; or they gave the
//!   display input, then none for `IDLE_DONE`, with no press held.
//! - Ask. The user's collapse or switch also opens a Control Request
//!   (`Ask::Control { left: true }`), unless one is open or they kept
//!   control. The Viewer showing the display again withdraws it.
//! - Withdraw. Any input on the display, the Viewer showing it again, or
//!   the user's Keep to a Control Request. Each gives the next signal a
//!   new id. After Keep neither a signal nor that ask comes until the user
//!   gives the display input made after it.
//! - Admit. The user's input comes through one entry, `user_input`, with
//!   when they made it and the Takeover epoch it was forwarded under:
//!   input meant for a Takeover that has ended counts for no other.
//! - Hold. A press is never idle. The Viewer leaving the display ends a
//!   press held there, whoever moved it, as the user's input at that
//!   moment, and none can be held there until the Viewer is back; only
//!   the user's own collapse or switch is a signal ([`Departure`]).
//! - Hear. A wait finds a signal once the guard has passed, looks at the
//!   display with its waiter still in place, and tells its agent only if
//!   the signal still stands after the look ([`Step`], `hear`). An answer
//!   that comes during the look, a hand-back or a Keep, wins.
//! - Deadline. A wait has one, set when it starts ([`Hearing`]). A signal
//!   withdrawn during the look leaves what is left of it, however short.
//! - Resume. On the id the agent heard, past the guard, with no press
//!   held, and never after Keep without fresh input.

use crate::host::Instant;
use crate::model::{Display, DisplayId, Displays};
#[cfg(not(test))]
use crate::prelude::*;
use crate::request::{Ask, Effect, Kind, Resolution};
use alloc::collections::VecDeque;
use core::time::Duration;

/// Quiet on the display, after the user's input there, that counts as a
/// Done Signal.
pub const IDLE_DONE: Duration = Duration::from_secs(20);

/// The agent may not end a Takeover within this long of the user's last
/// input on the display: they may still be at it.
pub const RESUME_GUARD: Duration = Duration::from_secs(5);

/// How long the notice that the agent went on shows under the menu bar
/// icon.
pub const RESUMED_NOTICE: Duration = Duration::from_secs(15);

/// How often a wait for control looks for a Done Signal.
pub const HEAR_EVERY: Duration = Duration::from_millis(250);

/// How long a wait for control's look at the display may take before it
/// tells the agent without a screenshot (ADR 0027).
pub const LOOK_LIMIT: Duration = Duration::from_secs(3);

/// How long a wait for control lasts when the agent names no time, and
/// the least and the most it may ask for, in seconds.
pub const WAIT_SECONDS: f64 = 100.0;
pub const WAIT_SECONDS_MIN: f64 = 1.0;
pub const WAIT_SECONDS_MAX: f64 = 600.0;

/// Why the user may be done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// They collapsed the Viewer.
    ViewerClosed,
    /// They switched the Viewer to another display.
    ViewerSwitched,
    /// They gave the display no input for `IDLE_DONE` after using it.
    Idle,
}

impl Signal {
    /// The control socket's name for it.
    pub fn tag(self) -> &'static str {
        match self {
            Self::ViewerClosed => "viewerClosed",
            Self::ViewerSwitched => "viewerSwitched",
            Self::Idle => "idle",
        }
    }

    pub fn parse(tag: &str) -> Option<Self> {
        [Self::ViewerClosed, Self::ViewerSwitched, Self::Idle]
            .into_iter()
            .find(|s| s.tag() == tag)
    }

    /// What the agent hears, in English.
    pub fn reason(self) -> String {
        match self {
            Self::ViewerClosed => "the user collapsed the Viewer".into(),
            Self::ViewerSwitched => "the user switched the Viewer to another display".into(),
            Self::Idle => format!(
                "the user hasn't touched the display for {} s",
                IDLE_DONE.as_secs()
            ),
        }
    }
}

/// How the Viewer stopped showing a display. Every one ends a press held
/// there; only the user's own is a Done Signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Departure {
    /// The user collapsed the Viewer.
    Collapsed,
    /// The user switched the Viewer to another display.
    Switched,
    /// The app moved or closed the Viewer itself, as when a display ends
    /// or a window asks to save: no sign of the user.
    ByApp,
}

impl Departure {
    /// The Viewer left a display: `by_user` when the user did it,
    /// `switched` when it went on to another display.
    pub fn of(by_user: bool, switched: bool) -> Self {
        match (by_user, switched) {
            (false, _) => Self::ByApp,
            (true, true) => Self::Switched,
            (true, false) => Self::Collapsed,
        }
    }

    fn signal(self) -> Option<Signal> {
        match self {
            Self::Collapsed => Some(Signal::ViewerClosed),
            Self::Switched => Some(Signal::ViewerSwitched),
            Self::ByApp => None,
        }
    }
}

/// A Done Signal and its id. The agent's resume names the id it heard,
/// so a signal withdrawn since (the user came back) can't end the
/// Takeover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Current {
    pub signal: Signal,
    pub id: u64,
}

/// Why the agent may not end the Takeover itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No Takeover on a live display: the agent has control already.
    NotInTakeover,
    /// The user answered Keep and hasn't touched the display since: they
    /// keep control on purpose.
    Kept,
    /// No current Done Signal: only the user can hand the display back.
    NoSignal,
    /// A signal stands, but not the one the agent heard: the user came
    /// back since. A wait hears the new one.
    Stale,
    /// The user holds a press, or touched the display this long ago,
    /// within `RESUME_GUARD`.
    RecentInput(Duration),
}

impl Refused {
    pub fn tag(self) -> &'static str {
        match self {
            Self::NotInTakeover => "notInTakeover",
            Self::Kept => "kept",
            Self::NoSignal => "noSignal",
            Self::Stale => "stale",
            Self::RecentInput(_) => "recentInput",
        }
    }
}

/// A display's Takeover as one value, for everything that copies it:
/// whether it is on, and its epoch, which each start and end bumps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Takeover {
    pub on: bool,
    pub epoch: u64,
}

/// The user's input on a display in the Viewer, as the Viewer forwarded
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserInput {
    /// When the user made it.
    pub at: Instant,
    /// The display's Takeover epoch when the Viewer forwarded it.
    pub epoch: u64,
    /// A press, a scroll or a key: the user's first takes the display
    /// over. Motion and a drag's steps only count during a Takeover.
    pub takes_over: bool,
    /// A press is still held after it.
    pub held: bool,
}

impl UserInput {
    /// Queue `input` on `display` behind `queue`, the input waiting for
    /// admission. Input like the last one waiting, on the same display
    /// under the same Takeover with the same hold and neither taking over,
    /// moves its time on instead: a stream of motion keeps one entry and
    /// its latest time. Whether the queue was empty.
    pub fn enqueue(queue: &mut Vec<(DisplayId, Self)>, display: DisplayId, input: Self) -> bool {
        let was_empty = queue.is_empty();
        match queue.last_mut() {
            Some((d, last))
                if *d == display
                    && !last.takes_over
                    && !input.takes_over
                    && (last.epoch, last.held) == (input.epoch, input.held) =>
            {
                last.at = last.at.max(input.at);
            }
            _ => queue.push((display, input)),
        }
        was_empty
    }
}

/// One Takeover's watch for Done Signals. A new Takeover starts a new one,
/// whose ids go on from the last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// The user's last input on the display during the Takeover.
    last_input: Option<Instant>,
    /// Where the quiet for the idle signal starts: the last input, or the
    /// Viewer coming back after it. None until the user touches the
    /// display.
    quiet_since: Option<Instant>,
    /// The user holds a press in the Viewer: never idle. Never while the
    /// Viewer is `away`.
    held: bool,
    /// The Viewer stopped showing the display and hasn't come back: no
    /// press can be held there, whatever a report still on its way says.
    away: bool,
    /// The user took the Viewer off the display since that input.
    left: Option<Signal>,
    /// Bumped by every change that withdraws or makes a signal: the id of
    /// the signal that stands now.
    epoch: u64,
    /// The id a wait told its agent.
    heard: Option<u64>,
    /// When the user answered Keep to a Control Request: no signal
    /// stands, and leaving the Viewer asks nothing, until they give the
    /// display input after it.
    kept: Option<Instant>,
    /// The display's Takeover epoch, bumped as each Takeover starts and
    /// ends: odd while one is on.
    takeover: u64,
}

impl Watch {
    /// The next Takeover's watch: nothing stands, and no id repeats.
    pub fn reset(&mut self) {
        *self = Self {
            epoch: self.epoch + 1,
            takeover: self.takeover + 1,
            ..Default::default()
        };
    }

    /// The user's input on the display: whatever signal there was is gone,
    /// and the quiet starts over.
    pub fn input(&mut self, at: Instant) {
        self.last_input = Some(self.last_input.map_or(at, |t| t.max(at)));
        // Input that drains after the Viewer left was on its way before,
        // and input made before a Keep came before it: each counts for
        // the touch guard, but withdraws neither the departure's signal
        // nor the Keep.
        if self.away || self.kept.is_some_and(|k| at < k) {
            return;
        }
        self.quiet_since = Some(self.quiet_since.map_or(at, |t| t.max(at)));
        self.left = None;
        self.kept = None;
        self.epoch += 1;
    }

    /// The user answered Keep at `at`: they keep control on purpose.
    /// Every signal issued so far is withdrawn, and none stands, the
    /// Viewer leaving included, until they give the display input after
    /// it and a fresh collapse or quiet follows.
    pub fn keep(&mut self, at: Instant) {
        self.kept = Some(at);
        self.left = None;
        self.quiet_since = None;
        self.epoch += 1;
    }

    /// A press goes down (`held`) or comes up on the display: input, and
    /// no idle signal while it is held. One reported after the Viewer
    /// left the display was on its way when it left: input still, but it
    /// holds nothing, as its release could never come.
    pub fn press(&mut self, at: Instant, held: bool) {
        self.input(at);
        self.held = held && !self.away;
    }

    /// The Viewer stopped showing the display at `at`. No press reaches
    /// it any more, so one held ends here, whoever moved the Viewer, and
    /// counts as the user's input at that moment: they were at it. Only
    /// the user's own collapse or switch is a signal. Whether to ask the
    /// user at once: theirs, and they haven't kept control.
    pub fn viewer_left(&mut self, at: Instant, how: Departure) -> bool {
        if self.held {
            self.press(at, false);
        }
        self.away = true;
        let Some(signal) = how.signal() else {
            return false;
        };
        if self.left.is_none() {
            self.left = Some(signal);
            self.epoch += 1;
        }
        self.kept.is_none()
    }

    /// The Viewer shows the display again at `at`: the user is back to
    /// watch. Any signal is withdrawn, and the quiet starts over.
    pub fn viewer_back(&mut self, at: Instant) {
        self.away = false;
        self.left = None;
        if let Some(t) = self.quiet_since {
            self.quiet_since = Some(t.max(at));
        }
        self.epoch += 1;
    }

    /// The signal that stands now, heard or not.
    pub fn current(&self, now: Instant) -> Option<Current> {
        if self.kept.is_some() {
            return None;
        }
        let signal = self.left.or_else(|| {
            self.quiet_since
                .filter(|t| !self.held && now.saturating_duration_since(*t) >= IDLE_DONE)
                .map(|_| Signal::Idle)
        })?;
        Some(Current {
            signal,
            id: self.epoch,
        })
    }

    /// Refused while the user holds a press or touched the display within
    /// `RESUME_GUARD`.
    fn guard(&self, now: Instant) -> Result<(), Refused> {
        if self.held {
            return Err(Refused::RecentInput(Duration::ZERO));
        }
        match self.last_input.map(|t| now.saturating_duration_since(t)) {
            Some(ago) if ago < RESUME_GUARD => Err(Refused::RecentInput(ago)),
            _ => Ok(()),
        }
    }

    /// The signal a wait has yet to tell its agent, and only when the
    /// agent could act on it: past the guard. Nothing is marked: the wait
    /// looks at the display first, then calls `hear`.
    pub fn to_hear(&self, now: Instant) -> Option<Current> {
        self.current(now)
            .filter(|c| self.heard != Some(c.id) && self.guard(now).is_ok())
    }

    /// The wait looked at the display and tells its agent signal `id`, if
    /// it still stands. It is heard from here, so the next wait doesn't
    /// return at once with the same news; one withdrawn during the look
    /// is never told.
    pub fn hear(&mut self, id: u64, now: Instant) -> Option<Current> {
        let current = self.to_hear(now).filter(|c| c.id == id)?;
        self.heard = Some(id);
        Some(current)
    }

    /// Whether the agent may end the Takeover now on signal `id`, which a
    /// wait told it.
    pub fn may_resume(&self, id: u64, now: Instant) -> Result<Signal, Refused> {
        if self.kept.is_some() {
            return Err(Refused::Kept);
        }
        let current = self.current(now).ok_or(Refused::NoSignal)?;
        if current.id != id || self.heard != Some(id) {
            return Err(Refused::Stale);
        }
        self.guard(now)?;
        Ok(current.signal)
    }
}

/// One wait for control, from the call to its answer. It has one deadline,
/// set when it starts: a Done Signal withdrawn while the wait looked at
/// the display leaves what is left of it, however short, and never a
/// second more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hearing {
    deadline: Instant,
    /// The asker's MCP server understands Done Signals. One built before
    /// ADR 0027 hears only the hand-back.
    signals: bool,
}

impl Hearing {
    /// A wait that starts at `now` and lasts `asked` seconds:
    /// `WAIT_SECONDS` when the agent names none, and within
    /// `WAIT_SECONDS_MIN` and `WAIT_SECONDS_MAX`.
    pub fn new(now: Instant, asked: Option<f64>, signals: bool) -> Self {
        let seconds = asked
            .filter(|s| s.is_finite())
            .unwrap_or(WAIT_SECONDS)
            .clamp(WAIT_SECONDS_MIN, WAIT_SECONDS_MAX);
        Self {
            deadline: now + Duration::from_secs_f64(seconds),
            signals,
        }
    }

    /// How much of the wait's original timeout budget remains at `now`.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }
}

/// What a wait for control does next, while no answer has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing to tell yet: sleep this long at most, then ask again. It
    /// never runs past the deadline.
    Sleep(Duration),
    /// A Done Signal stands that no wait has told its agent: look at the
    /// display with the waiter still in place for at most `budget` (capped at
    /// `LOOK_LIMIT` and the wait's remaining deadline), then `hear_done_signal`.
    Look { signal: Current, budget: Duration },
    /// The deadline has passed.
    TimedOut,
}

impl<H> Displays<H> {
    fn in_takeover(&mut self, id: DisplayId) -> Option<&mut Display<H>> {
        self.get_mut(id).filter(|d| d.takeover && d.is_live())
    }

    fn watched(&mut self, id: DisplayId) -> Option<&mut Watch> {
        self.in_takeover(id).map(|d| &mut d.takeover_watch)
    }

    fn watch(&self, id: DisplayId) -> Option<&Watch> {
        self.get(id)
            .filter(|d| d.takeover && d.is_live())
            .map(|d| &d.takeover_watch)
    }

    /// Display `id`'s Takeover now.
    pub fn takeover(&self, id: DisplayId) -> Takeover {
        self.get(id).map_or_else(Takeover::default, |d| Takeover {
            on: d.takeover,
            epoch: d.takeover_watch.takeover,
        })
    }

    /// The user's input on display `id` in the Viewer, in the order the
    /// Viewer forwarded it: the one entry for it. Their first press,
    /// scroll or key while the agent has the display takes it over. Input
    /// counts for the Takeover it was forwarded under or, forwarded while
    /// the agent had the display, for the one it started: never for a
    /// later one. Input on its way as the user handed back or the agent
    /// resumed changes nothing.
    pub fn user_input(&mut self, id: DisplayId, input: UserInput) -> Vec<Effect> {
        let effects = if input.takes_over && self.takeover(id).epoch == input.epoch {
            self.begin_takeover(id)
        } else {
            Vec::new()
        };
        // Odd while on: the Takeover the input was forwarded under, or
        // the next one.
        let meant = input.epoch | 1;
        if let Some(w) = self.watched(id).filter(|w| w.takeover == meant) {
            w.press(input.at, input.held);
        }
        effects
    }

    /// The Viewer stopped showing display `id`, the user's doing or the
    /// app's. The user's collapse or switch asks them at once whether the
    /// agent may continue, with a Control Request of Agent Screen's own,
    /// unless one is open or they kept control. Whether it asked.
    pub fn note_viewer_left(&mut self, id: DisplayId, at: Instant, how: Departure) -> bool {
        let Some(d) = self.in_takeover(id) else {
            return false;
        };
        let ask = d.takeover_watch.viewer_left(at, how) && !d.requests.is_open(Kind::Control);
        if ask {
            let left = Ask::Control {
                reason: String::new(),
                left: true,
            };
            d.requests.open(left, None);
        }
        ask
    }

    /// The Viewer shows display `id` again: the user is back, and the ask
    /// their leaving opened goes. Whether it went.
    pub fn note_viewer_back(&mut self, id: DisplayId, at: Instant) -> bool {
        let Some(d) = self.in_takeover(id) else {
            return false;
        };
        d.takeover_watch.viewer_back(at);
        let left = d.requests.control().is_some_and(|(_, left)| left);
        if left {
            d.requests.resolve(Kind::Control, Resolution::Withdrawn);
        }
        left
    }

    /// Whether the user holds a press on display `id` during its Takeover.
    pub fn takeover_press_held(&self, id: DisplayId) -> bool {
        self.watch(id).is_some_and(|w| w.held)
    }

    /// The Done Signal that stands on display `id` now, heard or not.
    pub fn done_signal(&self, id: DisplayId, now: Instant) -> Option<Current> {
        self.watch(id)?.current(now)
    }

    /// What display `id`'s wait `hearing` does next, while no answer has
    /// come.
    pub fn wait_step(&self, id: DisplayId, hearing: &Hearing, now: Instant) -> Step {
        let left = hearing.remaining(now);
        if left.is_zero() {
            return Step::TimedOut;
        }
        if !hearing.signals {
            return Step::Sleep(left);
        }
        match self.watch(id).and_then(|w| w.to_hear(now)) {
            Some(signal) => Step::Look {
                signal,
                budget: left.min(LOOK_LIMIT),
            },
            None => Step::Sleep(left.min(HEAR_EVERY)),
        }
    }

    /// The wait looked at display `id` after `Step::Look` and tells its
    /// agent signal `signal`, if it still stands; None when the user
    /// withdrew it meanwhile, and the wait goes on.
    pub fn hear_done_signal(
        &mut self,
        id: DisplayId,
        signal: u64,
        now: Instant,
    ) -> Option<Current> {
        self.watched(id)?.hear(signal, now)
    }

    /// The agent saw its step done after hearing Done Signal `signal` and
    /// ends the Takeover itself, as the hand-back would: its requests and
    /// waits hear the same, and an open Control Request ends handed back.
    /// Refused without that signal current, after the user's Keep, or
    /// while the user holds a press or touched the display within
    /// `RESUME_GUARD`.
    pub fn agent_resume(
        &mut self,
        id: DisplayId,
        signal: u64,
        now: Instant,
    ) -> Result<(Signal, Vec<Effect>), Refused> {
        let signal = self
            .watch(id)
            .ok_or(Refused::NotInTakeover)?
            .may_resume(signal, now)?;
        Ok((signal, self.end_takeover(id)))
    }
}

/// A notice that an agent ended a Takeover itself (ADR 0027).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub display: DisplayId,
    pub agent: String,
    pub reason: String,
}

/// The notices waiting to show, one at a time, in the order the agents
/// went on. Each shows for the whole `RESUMED_NOTICE`, with Take Over for
/// its display; one hidden behind another card gets its whole time again
/// when it shows. None is dropped unseen, except when the user takes its
/// display over again or the display ends.
#[derive(Clone, Debug, Default)]
pub struct Notices {
    queue: VecDeque<(Notice, Option<Instant>)>,
}

impl Notices {
    /// A new notice. One for a display already waiting takes its place,
    /// to show from the start.
    pub fn push(&mut self, notice: Notice) {
        match self
            .queue
            .iter_mut()
            .find(|(n, _)| n.display == notice.display)
        {
            Some(slot) => *slot = (notice, None),
            None => self.queue.push_back((notice, None)),
        }
    }

    /// The notice to show now.
    pub fn front(&self) -> Option<&Notice> {
        self.queue.front().map(|(n, _)| n)
    }

    /// How many wait, the shown one included.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The front notice is on screen from `now`: when it starts showing,
    /// the time it ends.
    pub fn show(&mut self, now: Instant) -> Option<Instant> {
        let (_, since) = self.queue.front_mut()?;
        if since.is_some() {
            return None;
        }
        *since = Some(now);
        Some(now + RESUMED_NOTICE)
    }

    /// The front notice went behind another card: it gets its whole time
    /// again when it shows.
    pub fn hide(&mut self) {
        if let Some((_, since)) = self.queue.front_mut() {
            *since = None;
        }
    }

    /// The front notice has shown for its whole time: it goes. Whether it
    /// went.
    pub fn expire(&mut self, now: Instant) -> bool {
        let over = self
            .queue
            .front()
            .and_then(|(_, since)| *since)
            .is_some_and(|since| now.saturating_duration_since(since) >= RESUMED_NOTICE);
        if over {
            self.queue.pop_front();
        }
        over
    }

    /// OK or Take Over on display `display`'s notice: it goes.
    pub fn dismiss(&mut self, display: DisplayId) -> Option<Notice> {
        let at = self.queue.iter().position(|(n, _)| n.display == display)?;
        self.queue.remove(at).map(|(n, _)| n)
    }

    /// Keep only the notices whose display `keep` says still matters.
    pub fn retain(&mut self, mut keep: impl FnMut(DisplayId) -> bool) {
        self.queue.retain(|(n, _)| keep(n.display));
    }
}

#[cfg(test)]
mod tests;
