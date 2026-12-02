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
//!   gives the display input again.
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

use crate::model::{Display, DisplayId, Displays};
use crate::request::{Ask, Effect, Kind, Resolution};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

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
            Signal::ViewerClosed => "viewerClosed",
            Signal::ViewerSwitched => "viewerSwitched",
            Signal::Idle => "idle",
        }
    }

    pub fn parse(tag: &str) -> Option<Self> {
        [Signal::ViewerClosed, Signal::ViewerSwitched, Signal::Idle]
            .into_iter()
            .find(|s| s.tag() == tag)
    }

    /// What the agent hears, in English.
    pub fn reason(self) -> String {
        match self {
            Signal::ViewerClosed => "the user collapsed the Viewer".into(),
            Signal::ViewerSwitched => "the user switched the Viewer to another display".into(),
            Signal::Idle => format!(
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
            (false, _) => Departure::ByApp,
            (true, true) => Departure::Switched,
            (true, false) => Departure::Collapsed,
        }
    }

    fn signal(self) -> Option<Signal> {
        match self {
            Departure::Collapsed => Some(Signal::ViewerClosed),
            Departure::Switched => Some(Signal::ViewerSwitched),
            Departure::ByApp => None,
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
            Refused::NotInTakeover => "notInTakeover",
            Refused::Kept => "kept",
            Refused::NoSignal => "noSignal",
            Refused::Stale => "stale",
            Refused::RecentInput(_) => "recentInput",
        }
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
    /// The user answered Keep to a Control Request: no signal stands, and
    /// leaving the Viewer asks nothing, until they give the display input
    /// again.
    kept: bool,
}

impl Watch {
    /// The next Takeover's watch: nothing stands, and no id repeats.
    pub fn reset(&mut self) {
        *self = Watch {
            epoch: self.epoch + 1,
            ..Default::default()
        };
    }

    /// The user's input on the display: whatever signal there was is gone,
    /// and the quiet starts over.
    pub fn input(&mut self, at: Instant) {
        self.last_input = Some(self.last_input.map_or(at, |t| t.max(at)));
        // Input that drains after the Viewer left was on its way before:
        // it counts for the touch guard, but withdraws neither the
        // departure's signal nor a Keep.
        if self.away {
            return;
        }
        self.quiet_since = Some(self.quiet_since.map_or(at, |t| t.max(at)));
        self.left = None;
        self.kept = false;
        self.epoch += 1;
    }

    /// The user answered Keep: they keep control on purpose. Every signal
    /// issued so far is withdrawn, and none stands, the Viewer leaving
    /// included, until they give the display input again and a fresh
    /// collapse or quiet follows.
    pub fn keep(&mut self) {
        self.kept = true;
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
        !self.kept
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
        if self.kept {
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

    /// Whether the agent may end the Takeover now on signal `id`.
    pub fn may_resume(&self, id: u64, now: Instant) -> Result<Signal, Refused> {
        if self.kept {
            return Err(Refused::Kept);
        }
        let current = self.current(now).ok_or(Refused::NoSignal)?;
        if current.id != id {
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
            .unwrap_or(WAIT_SECONDS)
            .clamp(WAIT_SECONDS_MIN, WAIT_SECONDS_MAX);
        Self {
            deadline: now + Duration::from_secs_f64(seconds),
            signals,
        }
    }
}

/// What a wait for control does next, while no answer has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing to tell yet: sleep this long at most, then ask again. It
    /// never runs past the deadline.
    Sleep(Duration),
    /// A Done Signal stands that no wait has told its agent: look at the
    /// display with the waiter still in place, then `hear_done_signal`.
    Look(Current),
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

    /// The user gave display `id` input in the Viewer, during its Takeover.
    pub fn note_takeover_input(&mut self, id: DisplayId, at: Instant) {
        if let Some(w) = self.watched(id) {
            w.input(at);
        }
    }

    /// The user's press on display `id` went down (`held`) or came up.
    pub fn note_takeover_press(&mut self, id: DisplayId, at: Instant, held: bool) {
        if let Some(w) = self.watched(id) {
            w.press(at, held);
        }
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
        let left = hearing.deadline.saturating_duration_since(now);
        if left.is_zero() {
            return Step::TimedOut;
        }
        if !hearing.signals {
            return Step::Sleep(left);
        }
        match self.watch(id).and_then(|w| w.to_hear(now)) {
            Some(signal) => Step::Look(signal),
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
mod tests {
    use super::*;
    use crate::model::Owner;
    use crate::request::{Answer, ControlAsk, Wait};

    fn displays() -> Displays<()> {
        let mut d = Displays::default();
        let owner = Owner {
            session_key: "s".into(),
            client: "Codex".into(),
            title: "Sign in".into(),
            connection: 1,
        };
        d.add(7, "d7".into(), (800.0, 600.0), Some(owner), ());
        d.add(8, "d8".into(), (800.0, 600.0), None, ());
        d
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn signal(w: &Watch, now: Instant) -> Option<Signal> {
        w.current(now).map(|c| c.signal)
    }

    /// A wait finds a signal and tells its agent at once: a look that
    /// takes no time.
    fn take(w: &mut Watch, now: Instant) -> Option<Current> {
        let found = w.to_hear(now)?;
        w.hear(found.id, now)
    }

    fn take_on(d: &mut Displays<()>, now: Instant) -> Option<Current> {
        let hearing = Hearing::new(now, None, true);
        match d.wait_step(7, &hearing, now) {
            Step::Look(found) => d.hear_done_signal(7, found.id, now),
            _ => None,
        }
    }

    /// Whether Agent Screen's own ask, from the user leaving the Viewer,
    /// is open on display 7.
    fn left_ask(d: &Displays<()>) -> bool {
        d.get(7)
            .unwrap()
            .requests
            .control()
            .is_some_and(|(_, left)| left)
    }

    fn waiter(d: &mut Displays<()>) -> futures::channel::oneshot::Receiver<crate::request::Woken> {
        let Wait::Later(rx) = d.wait_for_control(7) else {
            panic!("a Takeover waits");
        };
        rx
    }

    #[test]
    fn no_signal_until_the_viewer_leaves_or_the_user_goes_quiet() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.current(t + secs(600)), None, "never touched, never idle");
        w.input(t);
        assert_eq!(w.current(t + secs(19)), None);
        assert_eq!(signal(&w, t + IDLE_DONE), Some(Signal::Idle));
        w.input(t + secs(25));
        assert_eq!(w.current(t + secs(30)), None, "input withdraws it");
        w.viewer_left(t + secs(30), Departure::Collapsed);
        assert_eq!(signal(&w, t + secs(30)), Some(Signal::ViewerClosed));
    }

    /// GH#352 review 1: reopening the Viewer withdraws the signal, and an
    /// old input can't make an idle one the moment the user is back.
    #[test]
    fn coming_back_withdraws_the_signal_and_starts_the_quiet_over() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t, Departure::Collapsed);
        let heard = take(&mut w, t + secs(30)).unwrap();
        w.viewer_back(t + secs(40));
        assert_eq!(w.current(t + secs(40)), None, "no idle from the old input");
        assert_eq!(w.may_resume(heard.id, t + secs(41)), Err(Refused::NoSignal));
        let idle = w.current(t + secs(40) + IDLE_DONE).unwrap();
        assert_eq!(idle.signal, Signal::Idle, "a whole new quiet signals");
        assert_eq!(
            w.may_resume(heard.id, t + secs(40) + IDLE_DONE),
            Err(Refused::Stale),
            "only the signal the agent heard ends it"
        );
    }

    /// GH#352 review 2: no idle and no resume while the user holds a
    /// press, however long the drag.
    #[test]
    fn a_held_press_is_never_idle_nor_resumed() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.press(t, true);
        assert_eq!(w.current(t + secs(60)), None);
        w.left = Some(Signal::ViewerClosed);
        let id = w.current(t + secs(60)).unwrap().id;
        assert_eq!(
            w.may_resume(id, t + secs(60)),
            Err(Refused::RecentInput(Duration::ZERO))
        );
        // The release starts the quiet.
        let mut w = Watch::default();
        w.press(t, true);
        w.press(t + secs(60), false);
        assert_eq!(w.current(t + secs(70)), None);
        assert_eq!(signal(&w, t + secs(60) + IDLE_DONE), Some(Signal::Idle));
    }

    /// GH#352 reviews 3 and 4: every way the Viewer leaves ends a press
    /// held there, as the user's input that moment; only the user's own
    /// collapse or switch signals; a press reported after it holds
    /// nothing.
    #[test]
    fn every_departure_ends_a_held_press_and_only_the_users_signals() {
        let t = Instant::now();
        for (how, signal) in [
            (Departure::ByApp, None),
            (Departure::Collapsed, Some(Signal::ViewerClosed)),
            (Departure::Switched, Some(Signal::ViewerSwitched)),
        ] {
            let mut w = Watch::default();
            w.press(t, true);
            let gone = t + secs(60);
            assert_eq!(w.viewer_left(gone, how), signal.is_some(), "{how:?}");
            assert!(!w.held, "{how:?}: the press ends with the Viewer");
            assert_eq!(self::signal(&w, gone), signal, "{how:?}");
            assert_eq!(take(&mut w, gone + secs(4)), None, "{how:?}: the guard");
            w.press(gone, true);
            assert!(!w.held, "{how:?}: a late report holds nothing");
            w.viewer_back(gone + secs(30));
            w.press(gone + secs(31), true);
            assert!(w.held, "{how:?}: back on the display, a press holds");
        }
        assert_eq!(Departure::of(true, false), Departure::Collapsed);
        assert_eq!(Departure::of(true, true), Departure::Switched);
        assert_eq!(Departure::of(false, true), Departure::ByApp);
    }

    /// The new design (2026-12-02): the user's collapse or switch asks
    /// them at once, on a live display in a Takeover only; Let … Continue
    /// hands back, and the waiting agent hears the hand-back.
    #[test]
    fn the_users_leaving_asks_them_at_once() {
        let t = Instant::now();
        let mut d = displays();
        assert!(
            !d.note_viewer_left(7, t, Departure::Collapsed),
            "no Takeover"
        );
        assert!(
            d.begin_takeover(8).is_empty(),
            "no Agent Session, no Takeover"
        );
        assert!(!d.note_viewer_left(8, t, Departure::Collapsed));
        d.begin_takeover(7);
        assert!(!d.note_viewer_left(7, t, Departure::ByApp));
        assert!(!left_ask(&d), "the app's own move asks nothing");
        d.note_viewer_back(7, t);
        assert!(d.note_viewer_left(7, t, Departure::Switched));
        assert!(left_ask(&d));
        assert!(
            d.get(7).unwrap().asking().is_some(),
            "the card asks it, beside the Viewer too"
        );
        let mut rx = waiter(&mut d);
        assert!(
            !d.answer(7, Kind::Control, None, Answer::Continue)
                .unwrap()
                .is_empty()
        );
        assert!(!d.get(7).unwrap().takeover);
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(Resolution::HandedBack)
        );
    }

    /// Reopening the Viewer withdraws Agent Screen's ask; the agent's own
    /// ask takes its place and stays.
    #[test]
    fn coming_back_withdraws_the_ask_and_the_agents_own_stays() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        let mut rx = waiter(&mut d);
        d.note_viewer_left(7, t, Departure::Collapsed);
        assert!(d.note_viewer_back(7, t + secs(1)));
        assert!(!d.get(7).unwrap().requests.is_open(Kind::Control));
        assert!(rx.try_recv().unwrap().is_none(), "the wait goes on");
        d.note_viewer_left(7, t + secs(2), Departure::Collapsed);
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        assert_eq!(d.get(7).unwrap().requests.control(), Some(("Done?", false)));
        assert!(!d.note_viewer_back(7, t + secs(3)));
        assert!(d.get(7).unwrap().requests.is_open(Kind::Control));
        // With the agent's ask open, leaving opens no second one.
        assert!(!d.note_viewer_left(7, t + secs(4), Departure::Collapsed));
        assert_eq!(
            d.request_control(7, "Done?".into()),
            ControlAsk::AlreadyAsked
        );
    }

    /// Review r5: input already on its way when the Viewer left drains
    /// after it. It keeps the touch guard current but withdraws neither
    /// the collapse signal nor a Keep.
    #[test]
    fn input_draining_after_the_viewer_left_keeps_the_signal_and_keep() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t + secs(1), Departure::Collapsed);
        w.input(t + secs(1));
        w.press(t + secs(1), true);
        assert_eq!(
            signal(&w, t + secs(1) + RESUME_GUARD),
            Some(Signal::ViewerClosed),
            "the collapse still stands"
        );
        assert_eq!(w.last_input, Some(t + secs(1)));
        w.viewer_back(t + secs(2));
        w.input(t + secs(2));
        w.keep();
        w.viewer_left(t + secs(3), Departure::Collapsed);
        w.input(t + secs(3));
        assert!(w.kept, "a late input does not undo Keep");
    }

    /// Review r5: Agent Screen's own card is not the agent's request, so
    /// a withdraw leaves it and a timed-out wait is not on it.
    #[test]
    fn the_agents_withdraw_leaves_agent_screens_card() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_viewer_left(7, t, Departure::Collapsed);
        assert!(left_ask(&d));
        assert_eq!(d.waiting_on(7), None);
        assert!(!d.withdraw_control_request(7));
        assert!(left_ask(&d), "the card stays");
    }

    /// GH#352 reviews 2 and 3: Keep keeps the Takeover and withdraws every
    /// signal; no signal, ask or resume comes until fresh input.
    #[test]
    fn keep_withdraws_every_signal_and_ask_until_fresh_input() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let heard = take_on(&mut d, t + secs(6)).unwrap();
        let mut rx = waiter(&mut d);
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert!(d.get(7).unwrap().takeover);
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(Resolution::Kept),
            "the waiting agent hears it"
        );
        let later = t + secs(60);
        assert_eq!(d.done_signal(7, later), None);
        assert_eq!(d.agent_resume(7, heard.id, later), Err(Refused::Kept));
        d.note_viewer_back(7, later);
        assert!(
            !d.note_viewer_left(7, later, Departure::Collapsed),
            "no repeat ask"
        );
        assert_eq!(take_on(&mut d, later + IDLE_DONE), None);
        // Fresh input, then a collapse: a new ask and a new signal.
        d.note_viewer_back(7, later);
        d.note_takeover_input(7, later + secs(1));
        assert!(d.note_viewer_left(7, later + secs(2), Departure::Collapsed));
        let fresh = d.done_signal(7, later + secs(2)).unwrap();
        assert_ne!(fresh.id, heard.id);
        assert_eq!(
            d.agent_resume(7, heard.id, later + secs(9)),
            Err(Refused::Stale)
        );
    }

    /// GH#352 review 3: a signal inside the guard isn't marked heard; the
    /// wait hears it once the guard passes, once per signal.
    #[test]
    fn each_signal_wakes_one_wait_past_the_guard() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t, Departure::Collapsed);
        assert_eq!(take(&mut w, t + secs(4)), None, "within the guard");
        let heard = take(&mut w, t + RESUME_GUARD).unwrap();
        assert_eq!(heard.signal, Signal::ViewerClosed);
        assert_eq!(take(&mut w, t + secs(6)), None, "heard already");
        assert_eq!(
            signal(&w, t + secs(6)),
            Some(Signal::ViewerClosed),
            "it stands"
        );
        // Viewer input comes only with the Viewer back on the display.
        w.viewer_back(t + secs(10));
        w.input(t + secs(10));
        assert_eq!(
            take(&mut w, t + secs(10) + IDLE_DONE).map(|c| c.signal),
            Some(Signal::Idle),
            "new input, then quiet: new news"
        );
    }

    /// GH#352 review 3, finding 3: the wait keeps its waiter while it
    /// looks, so an answer given during the look is its answer; a signal
    /// is heard only if it stands after the look, and a dropped look
    /// leaves it for the next wait.
    #[test]
    fn a_signal_is_heard_only_when_it_stands_after_the_look() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let hearing = Hearing::new(t, Some(60.0), true);
        let Step::Look(found) = d.wait_step(7, &hearing, t + secs(6)) else {
            panic!("a signal to look at");
        };
        assert_eq!(d.wait_step(7, &hearing, t + secs(7)), Step::Look(found));
        d.note_viewer_back(7, t + secs(8));
        assert_eq!(d.hear_done_signal(7, found.id, t + secs(8)), None);
        assert_eq!(
            d.wait_step(7, &hearing, t + secs(8)),
            Step::Sleep(HEAR_EVERY)
        );
        // Leaving again: a new signal; the user's Keep during its look
        // reaches the waiter in place, and the signal is never told.
        d.note_viewer_left(7, t + secs(9), Departure::Collapsed);
        let Step::Look(again) = d.wait_step(7, &hearing, t + secs(9)) else {
            panic!("the new signal");
        };
        assert_ne!(again.id, found.id);
        let mut rx = waiter(&mut d);
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(Resolution::Kept)
        );
        assert_eq!(d.hear_done_signal(7, again.id, t + secs(10)), None);
    }

    #[test]
    fn resume_needs_the_heard_signal_and_no_recent_input() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.may_resume(0, t), Err(Refused::NoSignal));
        w.input(t);
        w.viewer_left(t, Departure::Collapsed);
        let id = w.current(t).unwrap().id;
        assert_eq!(
            w.may_resume(id, t + secs(1)),
            Err(Refused::RecentInput(secs(1)))
        );
        assert_eq!(w.may_resume(id + 1, t + RESUME_GUARD), Err(Refused::Stale));
        assert_eq!(w.may_resume(id, t + RESUME_GUARD), Ok(Signal::ViewerClosed));
    }

    /// Rule 3 of the new design: while the ask is up, the agent may still
    /// resume on the signal it heard; that ends the Takeover as the
    /// hand-back does, and the ask with it. First of the two wins.
    #[test]
    fn the_agents_resume_ends_the_takeover_and_the_ask() {
        let t = Instant::now();
        let mut d = displays();
        assert_eq!(d.agent_resume(7, 0, t), Err(Refused::NotInTakeover));
        d.request_help(7, "Sign in".into(), Vec::new(), true);
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        assert!(d.note_viewer_left(7, t, Departure::Collapsed));
        let mut rx = waiter(&mut d);
        let heard = take_on(&mut d, t + secs(6)).unwrap();
        let (signal, effects) = d.agent_resume(7, heard.id, t + secs(6)).unwrap();
        assert_eq!(signal, Signal::ViewerClosed);
        assert!(!effects.is_empty());
        let display = d.get(7).unwrap();
        assert!(!display.takeover && display.asking().is_none());
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(Resolution::TookOver)
        );
        assert_eq!(
            d.answer(7, Kind::Control, None, Answer::Continue),
            Err(crate::request::Unanswered::NotOpen),
            "the agent was first"
        );
    }

    /// GH#352 review 3, finding 1: a signal withdrawn just before the
    /// deadline leaves the wait what is left of its time, not a second.
    #[test]
    fn a_withdrawal_just_before_the_deadline_never_waits_past_it() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let hearing = Hearing::new(t, Some(10.0), true);
        let Step::Look(found) = d.wait_step(7, &hearing, t + ms(9_700)) else {
            panic!("a signal to look at");
        };
        d.note_viewer_back(7, t + ms(9_800));
        assert_eq!(d.hear_done_signal(7, found.id, t + ms(9_900)), None);
        assert_eq!(
            d.wait_step(7, &hearing, t + ms(9_900)),
            Step::Sleep(ms(100))
        );
        assert_eq!(d.wait_step(7, &hearing, t + ms(10_300)), Step::TimedOut);
    }

    /// One deadline within the floor and ceiling; an MCP server from
    /// before Done Signals sleeps to it and never looks.
    #[test]
    fn a_wait_has_one_deadline_and_old_servers_never_look() {
        let t = Instant::now();
        let mut d = displays();
        let step = |d: &Displays<()>, asked, signals, after| {
            d.wait_step(7, &Hearing::new(t, asked, signals), after)
        };
        assert_eq!(step(&d, Some(0.1), false, t), Step::Sleep(secs(1)));
        assert_eq!(step(&d, Some(0.1), false, t + secs(1)), Step::TimedOut);
        assert_eq!(step(&d, None, false, t), Step::Sleep(secs(100)));
        assert_eq!(step(&d, Some(9_000.0), false, t), Step::Sleep(secs(600)));
        assert_eq!(step(&d, Some(30.0), true, t), Step::Sleep(HEAR_EVERY));
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        assert_eq!(
            step(&d, Some(60.0), false, t + secs(10)),
            Step::Sleep(secs(50))
        );
        assert!(matches!(
            step(&d, Some(60.0), true, t + secs(10)),
            Step::Look(_)
        ));
    }

    #[test]
    fn a_new_takeover_starts_a_new_watch_with_new_ids() {
        let t = Instant::now();
        let mut d = displays();
        d.note_takeover_input(7, t);
        d.note_takeover_press(7, t, true);
        d.note_viewer_left(7, t, Departure::Collapsed);
        d.begin_takeover(7);
        assert_eq!(
            d.done_signal(7, t + secs(60)),
            None,
            "notes outside count for nothing"
        );
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let old = d.done_signal(7, t).unwrap();
        d.end_takeover(7);
        d.begin_takeover(7);
        assert_eq!(take_on(&mut d, t + secs(60)), None);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let new = d.done_signal(7, t).unwrap();
        assert_ne!(new.id, old.id, "an id from an old Takeover never matches");
    }

    #[test]
    fn signal_tags_round_trip() {
        for s in [Signal::ViewerClosed, Signal::ViewerSwitched, Signal::Idle] {
            assert_eq!(Signal::parse(s.tag()), Some(s));
        }
        assert_eq!(Signal::parse("nope"), None);
    }

    fn notice(display: DisplayId, reason: &str) -> Notice {
        Notice {
            display,
            agent: "Codex".into(),
            reason: reason.into(),
        }
    }

    /// GH#352 review 4: a second display's notice waits behind the first,
    /// which keeps its whole time.
    #[test]
    fn notices_queue_per_display_and_each_shows_its_whole_time() {
        let t = Instant::now();
        let mut n = Notices::default();
        n.push(notice(1, "a"));
        assert_eq!(n.show(t), Some(t + RESUMED_NOTICE));
        assert_eq!(n.show(t + secs(1)), None, "already showing");
        n.push(notice(2, "b"));
        assert_eq!(n.front().unwrap().display, 1, "the first keeps the card");
        assert!(!n.expire(t + secs(14)));
        assert!(n.expire(t + RESUMED_NOTICE));
        assert_eq!(n.front().unwrap().display, 2);
        assert!(
            !n.expire(t + secs(40)),
            "not shown yet: its time hasn't started"
        );
        assert_eq!(n.show(t + secs(40)), Some(t + secs(40) + RESUMED_NOTICE));
        assert!(n.expire(t + secs(40) + RESUMED_NOTICE));
        assert!(n.is_empty());
    }

    #[test]
    fn a_notice_behind_another_card_waits_and_gets_its_whole_time() {
        let t = Instant::now();
        let mut n = Notices::default();
        n.push(notice(1, "a"));
        n.show(t);
        // The Help Card comes up after 10 s.
        n.hide();
        assert!(!n.expire(t + secs(60)), "hidden: never dropped unseen");
        assert_eq!(n.show(t + secs(60)), Some(t + secs(60) + RESUMED_NOTICE));
        assert!(!n.expire(t + secs(70)));
        assert!(n.expire(t + secs(75)));
    }

    #[test]
    fn a_displays_new_notice_replaces_its_old_one_and_dismiss_names_the_display() {
        let t = Instant::now();
        let mut n = Notices::default();
        n.push(notice(1, "a"));
        n.push(notice(2, "b"));
        n.show(t);
        n.push(notice(1, "a2"));
        assert_eq!(n.len(), 2);
        assert_eq!(n.front().unwrap().reason, "a2");
        assert_eq!(n.show(t + secs(5)), Some(t + secs(5) + RESUMED_NOTICE));
        assert_eq!(n.dismiss(2).unwrap().reason, "b");
        assert_eq!(n.dismiss(2), None);
        n.retain(|d| d != 1);
        assert!(n.is_empty());
    }
}
