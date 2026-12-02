//! When a Takeover may be over without the user's hand-back (ADR 0027).
//!
//! The user often finishes the step an agent asked for, then collapses the
//! Viewer or walks away without pressing Let … Continue. A Done Signal
//! tells the agent's wait that the user may be done; it is never a
//! hand-back by itself. The agent looks, and only when it sees its step
//! done may it end the Takeover itself, on the signal it heard, and never
//! while the user holds a press or touched the display in the last
//! `RESUME_GUARD`.
//!
//! One [`Watch`] per Takeover owns the whole of it. The app and the MCP
//! server report what happened and read what it decides:
//!
//! - Issue. The user collapsed the Viewer, or switched it to another
//!   display, since their last input on this display; or they gave the
//!   display input, then none for `IDLE_DONE`, with no press held.
//! - Withdraw. Any input on the display, the Viewer showing it again, or
//!   the user's Keep to a Control Request. Each gives the next signal a
//!   new id. After Keep none stands until the user gives the display input
//!   again.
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
//! - Keep. A Keep no wait heard reaches the agent with its next wait, ask
//!   or resume, once. A resume on a signal the Keep withdrew is refused as
//!   kept, and asks the user nothing.
//! - Resume. On the id the agent heard, past the guard, with no press
//!   held.

use crate::model::{DisplayId, Displays};
use crate::request::Effect;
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
    /// The user answered Keep since that signal: they keep control on
    /// purpose, and aren't asked again.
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
    /// The user answered Keep to the agent's Control Request: no signal
    /// stands until they give the display input again.
    kept: bool,
    /// The last id that Keep withdrew: a resume on it, or on one before
    /// it, is refused as kept for the rest of the Takeover.
    kept_through: Option<u64>,
    /// That Keep hasn't reached the agent: no wait was there to hear it.
    keep_unheard: bool,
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
        self.quiet_since = Some(self.quiet_since.map_or(at, |t| t.max(at)));
        self.left = None;
        self.kept = false;
        self.epoch += 1;
    }

    /// The user answered Keep: they keep control on purpose. Every signal
    /// issued so far is withdrawn, and none stands, the Viewer leaving
    /// included, until they give the display input again and a fresh
    /// collapse or quiet follows. `heard`: a wait was there to tell the
    /// agent; else the agent's next wait, ask or resume tells it.
    pub fn keep(&mut self, heard: bool) {
        self.kept = true;
        self.kept_through = Some(self.epoch);
        self.keep_unheard = !heard;
        self.left = None;
        self.quiet_since = None;
        self.epoch += 1;
    }

    /// Whether the user's Keep still waits to reach the agent.
    pub fn keep_unheard(&self) -> bool {
        self.keep_unheard
    }

    /// The agent hears the user's Keep now, if it hadn't. Whether it
    /// hadn't.
    pub fn tell_keep(&mut self) -> bool {
        std::mem::take(&mut self.keep_unheard)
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
    /// the user's own collapse or switch is a signal.
    pub fn viewer_left(&mut self, at: Instant, how: Departure) {
        if self.held {
            self.press(at, false);
        }
        self.away = true;
        if let Some(signal) = how.signal()
            && self.left.is_none()
        {
            self.left = Some(signal);
            self.epoch += 1;
        }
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
        if self.kept || self.kept_through.is_some_and(|through| id <= through) {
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
    fn watched(&mut self, id: DisplayId) -> Option<&mut Watch> {
        self.get_mut(id)
            .filter(|d| d.takeover && d.is_live())
            .map(|d| &mut d.takeover_watch)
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
    /// app's.
    pub fn note_viewer_left(&mut self, id: DisplayId, at: Instant, how: Departure) {
        if let Some(w) = self.watched(id) {
            w.viewer_left(at, how);
        }
    }

    /// The Viewer shows display `id` again.
    pub fn note_viewer_back(&mut self, id: DisplayId, at: Instant) {
        if let Some(w) = self.watched(id) {
            w.viewer_back(at);
        }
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
    /// waits hear the same. Refused without that signal current, after
    /// the user's Keep, or while the user holds a press or touched the
    /// display within `RESUME_GUARD`. A refusal for the Keep tells the
    /// agent of it, so no wait says it again.
    pub fn agent_resume(
        &mut self,
        id: DisplayId,
        signal: u64,
        now: Instant,
    ) -> Result<(Signal, Vec<Effect>), Refused> {
        let w = self.watched(id).ok_or(Refused::NotInTakeover)?;
        match w.may_resume(signal, now) {
            Ok(signal) => Ok((signal, self.end_takeover(id))),
            Err(refused) => {
                if refused == Refused::Kept {
                    w.tell_keep();
                }
                Err(refused)
            }
        }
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
    use crate::request::{Kind, Resolution, Wait};

    fn displays() -> Displays<()> {
        let mut d = Displays::default();
        let owner = Owner {
            session_key: "s".into(),
            client: "Codex".into(),
            title: "Sign in".into(),
            connection: 1,
        };
        d.add(7, "d7".into(), (800.0, 600.0), Some(owner), ());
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

    #[test]
    fn no_signal_until_the_viewer_leaves_or_the_user_goes_quiet() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.current(t), None, "a Takeover alone is no signal");
        w.input(t);
        assert_eq!(w.current(t + secs(19)), None);
        assert_eq!(signal(&w, t + IDLE_DONE), Some(Signal::Idle));
        w.input(t + secs(25));
        assert_eq!(w.current(t + secs(30)), None, "input withdraws it");
    }

    #[test]
    fn a_takeover_never_touched_is_not_idle() {
        let t = Instant::now();
        let w = Watch::default();
        assert_eq!(w.current(t + secs(600)), None);
    }

    #[test]
    fn the_viewer_leaving_signals_and_coming_back_withdraws() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t, Departure::Collapsed);
        assert_eq!(signal(&w, t), Some(Signal::ViewerClosed));
        w.viewer_back(t + secs(1));
        assert_eq!(w.current(t + secs(1)), None);
        w.viewer_left(t + secs(1), Departure::Switched);
        assert_eq!(signal(&w, t + secs(1)), Some(Signal::ViewerSwitched));
        // Input after the Viewer left: it came back and the user used it.
        w.input(t + secs(2));
        assert_eq!(w.current(t + secs(3)), None);
    }

    /// GH#352 review 1: an old input must not make an idle signal the
    /// moment the user reopens the Viewer to watch.
    #[test]
    fn reopening_the_viewer_starts_the_quiet_over() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t, Departure::Collapsed);
        let heard = take(&mut w, t + secs(30)).unwrap();
        assert_eq!(heard.signal, Signal::ViewerClosed);
        w.viewer_back(t + secs(40));
        assert_eq!(w.current(t + secs(40)), None, "no idle from the old input");
        assert_eq!(take(&mut w, t + secs(40)), None);
        assert_eq!(
            w.may_resume(heard.id, t + secs(41)),
            Err(Refused::NoSignal),
            "the user is back: the heard signal can't end the Takeover"
        );
        let idle = w.current(t + secs(40) + IDLE_DONE).unwrap();
        assert_eq!(idle.signal, Signal::Idle, "a whole new quiet signals");
        assert_ne!(idle.id, heard.id);
        assert_eq!(
            w.may_resume(heard.id, t + secs(40) + IDLE_DONE),
            Err(Refused::Stale),
            "only the signal the agent heard ends it"
        );
        assert_eq!(
            w.may_resume(idle.id, t + secs(40) + IDLE_DONE),
            Ok(Signal::Idle)
        );
    }

    /// GH#352 review 2: no idle while the user holds a press, however long
    /// the drag.
    #[test]
    fn a_held_press_is_never_idle() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.press(t, true);
        assert_eq!(w.current(t + secs(60)), None);
        assert_eq!(take(&mut w, t + secs(60)), None);
        // The release starts the quiet.
        w.press(t + secs(60), false);
        assert_eq!(w.current(t + secs(70)), None);
        let idle = w.current(t + secs(60) + IDLE_DONE).unwrap();
        assert_eq!(idle.signal, Signal::Idle);
        // The Viewer collapsing mid-press ends the hold.
        w.press(t + secs(90), true);
        w.viewer_left(t + secs(95), Departure::Collapsed);
        assert!(!w.held, "the Viewer gone, no press reaches it");
    }

    /// GH#352 review 3, finding 2: the app moving the Viewer off a display
    /// mid-drag ends the press there, and is no Done Signal.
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
            // A long press without motion, then the Viewer goes.
            let gone = t + secs(60);
            w.viewer_left(gone, how);
            assert!(!w.held, "{how:?}: the press ends with the Viewer");
            assert_eq!(self::signal(&w, gone), signal, "{how:?}");
            // The user was at it that moment: neither idle nor a resume
            // until the quiet and the guard pass from there.
            assert_eq!(take(&mut w, gone + secs(4)), None, "{how:?}: the guard");
            if let Some(c) = w.current(gone) {
                assert!(matches!(
                    w.may_resume(c.id, gone + secs(4)),
                    Err(Refused::RecentInput(_))
                ));
            }
            if how == Departure::ByApp {
                assert_eq!(w.current(gone + secs(19)), None, "no idle from the press");
                assert_eq!(
                    self::signal(&w, gone + IDLE_DONE),
                    Some(Signal::Idle),
                    "the watch isn't held forever: quiet from the departure signals"
                );
            }
        }
        // With no press held, the app's move withdraws and makes nothing.
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t + secs(1), Departure::ByApp);
        assert_eq!(w.current(t + secs(19)), None);
        assert_eq!(signal(&w, t + IDLE_DONE), Some(Signal::Idle));
    }

    /// A press report still on its way when the Viewer left the display
    /// must not hold its watch: the release could never come.
    #[test]
    fn a_press_reported_after_the_viewer_left_holds_nothing() {
        let t = Instant::now();
        for how in [Departure::ByApp, Departure::Collapsed, Departure::Switched] {
            let mut w = Watch::default();
            w.press(t, true);
            w.viewer_left(t + secs(1), how);
            w.press(t + secs(1), true);
            assert!(!w.held, "{how:?}: the late report holds nothing");
            assert_eq!(
                signal(&w, t + secs(1) + IDLE_DONE),
                Some(Signal::Idle),
                "{how:?}: it is input, and quiet follows"
            );
            // Back on the display, a press holds again.
            w.viewer_back(t + secs(30));
            w.press(t + secs(31), true);
            assert!(w.held);
            assert_eq!(w.current(t + secs(120)), None);
        }
    }

    #[test]
    fn a_departure_is_the_users_only_when_they_made_it() {
        assert_eq!(Departure::of(true, false), Departure::Collapsed);
        assert_eq!(Departure::of(true, true), Departure::Switched);
        assert_eq!(Departure::of(false, false), Departure::ByApp);
        assert_eq!(Departure::of(false, true), Departure::ByApp);
    }

    #[test]
    fn a_resume_while_a_press_is_held_is_refused() {
        let t = Instant::now();
        // A signal stands with a press held: a resume on it waits for the
        // release.
        let w = Watch {
            left: Some(Signal::ViewerClosed),
            held: true,
            ..Default::default()
        };
        let id = w.current(t).unwrap().id;
        assert_eq!(
            w.may_resume(id, t + secs(30)),
            Err(Refused::RecentInput(Duration::ZERO))
        );
    }

    /// GH#352 review 3: a signal inside the guard isn't marked heard; the
    /// wait hears it once the guard passes.
    #[test]
    fn a_signal_is_heard_only_past_the_guard() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        w.viewer_left(t, Departure::Collapsed);
        assert_eq!(take(&mut w, t + secs(1)), None, "within the guard");
        assert_eq!(take(&mut w, t + secs(4)), None);
        let heard = take(&mut w, t + RESUME_GUARD).unwrap();
        assert_eq!(heard.signal, Signal::ViewerClosed);
        assert_eq!(w.may_resume(heard.id, t + RESUME_GUARD), Ok(heard.signal));
    }

    #[test]
    fn each_signal_wakes_one_wait() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        assert_eq!(
            take(&mut w, t + IDLE_DONE).map(|c| c.signal),
            Some(Signal::Idle)
        );
        assert_eq!(take(&mut w, t + secs(40)), None, "heard already");
        assert_eq!(signal(&w, t + secs(40)), Some(Signal::Idle), "it stands");
        // A new kind of news wakes again.
        w.viewer_left(t + secs(40), Departure::Collapsed);
        assert_eq!(
            take(&mut w, t + secs(41)).map(|c| c.signal),
            Some(Signal::ViewerClosed)
        );
        assert_eq!(take(&mut w, t + secs(42)), None);
        // New input, then quiet again: a new signal.
        w.input(t + secs(50));
        assert_eq!(
            take(&mut w, t + secs(50) + IDLE_DONE).map(|c| c.signal),
            Some(Signal::Idle)
        );
    }

    #[test]
    fn resume_needs_the_heard_signal_and_no_recent_input() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.may_resume(0, t), Err(Refused::NoSignal));
        w.input(t);
        assert_eq!(w.may_resume(0, t + secs(3)), Err(Refused::NoSignal));
        // Collapsed a second after the last key: the guard holds.
        w.viewer_left(t, Departure::Collapsed);
        let id = w.current(t).unwrap().id;
        assert_eq!(
            w.may_resume(id, t + secs(1)),
            Err(Refused::RecentInput(secs(1)))
        );
        assert_eq!(w.may_resume(id + 1, t + RESUME_GUARD), Err(Refused::Stale));
        assert_eq!(w.may_resume(id, t + RESUME_GUARD), Ok(Signal::ViewerClosed));
    }

    #[test]
    fn the_agents_resume_ends_the_takeover_as_the_hand_back_does() {
        let t = Instant::now();
        let mut d = displays();
        assert_eq!(d.agent_resume(7, 0, t), Err(Refused::NotInTakeover));
        d.request_help(7, "Sign in".into(), Vec::new(), true);
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(d.agent_resume(7, 0, t), Err(Refused::NoSignal));
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let current = d.done_signal(7, t).unwrap();
        assert_eq!(current.signal, Signal::ViewerClosed);
        assert_eq!(take_on(&mut d, t + secs(1)), None, "the guard");
        assert!(matches!(
            d.agent_resume(7, current.id, t + secs(1)),
            Err(Refused::RecentInput(_))
        ));
        assert!(d.get(7).unwrap().takeover, "refused: the Takeover stays");
        let Wait::Later(mut rx) = d.wait_for_control(7) else {
            panic!("a Takeover waits");
        };
        assert_eq!(take_on(&mut d, t + secs(6)), Some(current));
        let (signal, effects) = d.agent_resume(7, current.id, t + secs(6)).unwrap();
        assert_eq!(signal, Signal::ViewerClosed);
        assert!(!effects.is_empty());
        assert!(!d.get(7).unwrap().takeover);
        assert!(!d.get(7).unwrap().requests.is_open(Kind::Help));
        let woken = rx.try_recv().unwrap().unwrap();
        assert_eq!(woken.resolution, Resolution::TookOver);
    }

    #[test]
    fn keep_withdraws_every_signal_until_fresh_input() {
        use crate::request::{Answer, ControlAsk};
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let heard = take_on(&mut d, t + secs(6)).unwrap();
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert!(d.get(7).unwrap().takeover);
        let later = t + secs(60);
        assert_eq!(d.done_signal(7, later), None, "Keep withdraws the signal");
        assert_eq!(
            d.agent_resume(7, heard.id, later),
            Err(Refused::Kept),
            "the heard signal can't end the Takeover after Keep"
        );
        // Neither the old quiet nor the Viewer leaving again issues one.
        d.note_viewer_back(7, later);
        d.note_viewer_left(7, later, Departure::Collapsed);
        assert_eq!(d.done_signal(7, later + IDLE_DONE), None);
        assert_eq!(take_on(&mut d, later + IDLE_DONE), None);
        // Fresh input on the display, then quiet: a new signal, a new id.
        let back = later + secs(1);
        d.note_takeover_input(7, back);
        assert_eq!(d.done_signal(7, back + secs(1)), None);
        let fresh = d.done_signal(7, back + IDLE_DONE).unwrap();
        assert_eq!(fresh.signal, Signal::Idle);
        assert_ne!(fresh.id, heard.id);
        assert_eq!(
            d.agent_resume(7, heard.id, back + IDLE_DONE),
            Err(Refused::Kept),
            "the id Keep withdrew stays kept, whatever stands now"
        );
        assert!(d.agent_resume(7, fresh.id, back + IDLE_DONE).is_ok());
    }

    /// GH#352 review 3, finding 4: a resume on a signal the user's Keep
    /// withdrew is refused as kept, and never as "no signal", which would
    /// ask them again at once.
    #[test]
    fn a_resume_after_keep_is_refused_as_kept_and_asks_nothing() {
        use crate::request::{Answer, ControlAsk};
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let heard = take_on(&mut d, t + secs(6)).unwrap();
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        for id in [heard.id, heard.id + 1, heard.id + 9] {
            assert_eq!(d.agent_resume(7, id, t + secs(30)), Err(Refused::Kept));
        }
        assert!(
            !d.get(7).unwrap().requests.is_open(Kind::Control),
            "the refusal opens no Control Request"
        );
        // The refusal told the agent of the Keep: no wait says it again,
        // and its next ask is a new one.
        assert!(matches!(d.wait_for_control(7), Wait::Later(_)));
        assert_eq!(d.request_control(7, "Done now?".into()), ControlAsk::Asked);
        // The next Takeover starts clean.
        d.end_takeover(7);
        d.begin_takeover(7);
        assert_eq!(
            d.agent_resume(7, heard.id, t + secs(90)),
            Err(Refused::NoSignal)
        );
    }

    /// GH#352 review 3, finding 3: a Keep with no wait in place is kept
    /// for the agent's next wait, once, while the Takeover lasts, and the
    /// user isn't asked again before the agent hears it.
    #[test]
    fn a_keep_no_wait_heard_reaches_the_next_wait_once() {
        use crate::request::{Answer, ControlAsk, Woken};
        let mut d = displays();
        d.begin_takeover(7);
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        // The wait had returned already: nobody hears the answer.
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert_eq!(
            d.request_control(7, "Done?".into()),
            ControlAsk::Kept,
            "not asked again before the agent hears the Keep"
        );
        assert!(!d.get(7).unwrap().requests.is_open(Kind::Control));
        let Wait::Now(woken) = d.wait_for_control(7) else {
            panic!("the kept Keep answers at once");
        };
        assert_eq!(woken, Woken::of(Some(Kind::Control), Resolution::Kept));
        assert!(
            matches!(d.wait_for_control(7), Wait::Later(_)),
            "once: the next wait waits for the hand-back"
        );
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);

        // A Keep a wait hears isn't said twice.
        let Wait::Later(mut rx) = d.wait_for_control(7) else {
            panic!("a Takeover waits");
        };
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(Resolution::Kept)
        );
        assert!(matches!(d.wait_for_control(7), Wait::Later(_)));

        // An unheard Keep ends with its Takeover: the hand-back is the news.
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        d.end_takeover(7);
        let Wait::Now(woken) = d.wait_for_control(7) else {
            panic!("the agent has control");
        };
        assert_eq!(woken.resolution, Resolution::HandedBack);
        d.begin_takeover(7);
        assert!(matches!(d.wait_for_control(7), Wait::Later(_)));
    }

    /// GH#352 review 3, finding 3: the wait keeps its waiter while it
    /// looks at the display, so a Keep or a hand-back given during the
    /// look reaches it, and the withdrawn signal is never told.
    #[test]
    fn an_answer_during_the_look_reaches_the_wait_that_looks() {
        use crate::request::{Answer, ControlAsk};
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let Wait::Later(mut rx) = d.wait_for_control(7) else {
            panic!("a Takeover waits");
        };
        let hearing = Hearing::new(t, Some(30.0), true);
        let Step::Look(found) = d.wait_step(7, &hearing, t + secs(6)) else {
            panic!("a signal to look at");
        };
        // The user answers Keep while the screenshot is taken.
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(Resolution::Kept),
            "the waiter was in place"
        );
        assert_eq!(d.hear_done_signal(7, found.id, t + secs(7)), None);
        assert!(
            matches!(d.wait_for_control(7), Wait::Later(_)),
            "heard: not said again"
        );
    }

    /// The look marks nothing: a signal is heard only when the wait tells
    /// its agent, so a look that was given up leaves it for the next wait,
    /// and one withdrawn during the look is never told.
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
        // The call was dropped during the look: the next wait finds it.
        assert_eq!(d.wait_step(7, &hearing, t + secs(7)), Step::Look(found));
        // The user reopens the Viewer during this look.
        d.note_viewer_back(7, t + secs(8));
        assert_eq!(d.hear_done_signal(7, found.id, t + secs(8)), None);
        assert_eq!(
            d.wait_step(7, &hearing, t + secs(8)),
            Step::Sleep(HEAR_EVERY)
        );
        // They collapse it again: a new signal, told after its look.
        d.note_viewer_left(7, t + secs(9), Departure::Collapsed);
        let Step::Look(again) = d.wait_step(7, &hearing, t + secs(9)) else {
            panic!("the new signal");
        };
        assert_ne!(again.id, found.id);
        assert_eq!(d.hear_done_signal(7, again.id, t + secs(9)), Some(again));
        assert_eq!(
            d.wait_step(7, &hearing, t + secs(10)),
            Step::Sleep(HEAR_EVERY),
            "told once"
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
        // The user comes back while the wait looks, 100 ms before its end.
        d.note_viewer_back(7, t + ms(9_800));
        assert_eq!(d.hear_done_signal(7, found.id, t + ms(9_900)), None);
        assert_eq!(
            d.wait_step(7, &hearing, t + ms(9_900)),
            Step::Sleep(ms(100)),
            "what is left, not a 1 s floor"
        );
        assert_eq!(d.wait_step(7, &hearing, t + secs(10)), Step::TimedOut);
        // A look that ends past the deadline, its signal withdrawn: over.
        assert_eq!(d.wait_step(7, &hearing, t + ms(10_300)), Step::TimedOut);
    }

    #[test]
    fn a_wait_has_one_deadline_within_its_floor_and_ceiling() {
        let t = Instant::now();
        let d = displays();
        let step = |asked, signals, after| d.wait_step(7, &Hearing::new(t, asked, signals), after);
        // The floor is the agent's call, once: 1 s at least.
        assert_eq!(step(Some(0.1), false, t), Step::Sleep(secs(1)));
        assert_eq!(step(Some(0.1), false, t + secs(1)), Step::TimedOut);
        assert_eq!(step(None, false, t), Step::Sleep(secs(100)));
        assert_eq!(step(Some(9_000.0), false, t), Step::Sleep(secs(600)));
        // An MCP server from before Done Signals sleeps to the deadline.
        assert_eq!(step(Some(30.0), false, t + secs(10)), Step::Sleep(secs(20)));
        // One that hears them looks every HEAR_EVERY, and to the deadline
        // exactly when less is left.
        assert_eq!(step(Some(30.0), true, t), Step::Sleep(HEAR_EVERY));
        assert_eq!(
            step(Some(30.0), true, t + Duration::from_millis(29_900)),
            Step::Sleep(Duration::from_millis(100))
        );
    }

    #[test]
    fn a_wait_without_done_signals_never_looks() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let old = Hearing::new(t, Some(60.0), false);
        assert_eq!(d.wait_step(7, &old, t + secs(10)), Step::Sleep(secs(50)));
        assert!(matches!(
            d.wait_step(7, &Hearing::new(t, Some(60.0), true), t + secs(10)),
            Step::Look(_)
        ));
    }

    #[test]
    fn a_new_takeover_starts_a_new_watch_with_new_ids() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let old = d.done_signal(7, t).unwrap();
        d.end_takeover(7);
        d.begin_takeover(7);
        assert_eq!(d.done_signal(7, t + secs(60)), None);
        assert_eq!(take_on(&mut d, t + secs(60)), None);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, t, Departure::Collapsed);
        let new = d.done_signal(7, t).unwrap();
        assert_ne!(new.id, old.id, "an id from an old Takeover never matches");
    }

    #[test]
    fn notes_outside_a_takeover_change_nothing() {
        let t = Instant::now();
        let mut d = displays();
        d.note_takeover_input(7, t);
        d.note_takeover_press(7, t, true);
        d.note_viewer_left(7, t, Departure::Collapsed);
        d.begin_takeover(7);
        assert_eq!(d.done_signal(7, t + secs(60)), None);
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
