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
//! The signals, during a Takeover:
//! - the user collapsed the Viewer, or switched it to another display,
//!   since their last input on this display;
//! - the user gave the display input, then none for `IDLE_DONE`, with no
//!   press held.
//!
//! Reopening the Viewer on the display, or any input on it, withdraws a
//! signal and starts the quiet over; a new one may come later, with a new
//! id. The user's Keep to a Control Request withdraws every signal, and
//! none stands until they give the display input again. A wait hears a
//! signal once, and only once the guard has passed.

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
    /// The user holds a press in the Viewer: never idle.
    held: bool,
    /// The Viewer left the display since that input.
    left: Option<Signal>,
    /// Bumped by every change that withdraws or makes a signal: the id of
    /// the signal that stands now.
    epoch: u64,
    /// The id a wait heard.
    heard: Option<u64>,
    /// The user answered Keep to the agent's Control Request: no signal
    /// stands until they give the display input again.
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
    /// no idle signal while it is held.
    pub fn press(&mut self, at: Instant, held: bool) {
        self.input(at);
        self.held = held;
    }

    /// The Viewer stopped showing the display: collapsed, or `switched`
    /// to another one. No press reaches it any more.
    pub fn viewer_left(&mut self, switched: bool) {
        self.held = false;
        if self.left.is_none() {
            self.left = Some(if switched {
                Signal::ViewerSwitched
            } else {
                Signal::ViewerClosed
            });
            self.epoch += 1;
        }
    }

    /// The Viewer shows the display again at `at`: the user is back to
    /// watch. Any signal is withdrawn, and the quiet starts over.
    pub fn viewer_back(&mut self, at: Instant) {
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

    /// The current signal, once, and only when the agent could act on it:
    /// past the guard. A wait that hears it marks it heard, so the next
    /// wait doesn't return at once with the same news.
    pub fn take(&mut self, now: Instant) -> Option<Current> {
        let current = self.current(now)?;
        if self.heard == Some(current.id) || self.guard(now).is_err() {
            return None;
        }
        self.heard = Some(current.id);
        Some(current)
    }

    /// Whether the agent may end the Takeover now on signal `id`.
    pub fn may_resume(&self, id: u64, now: Instant) -> Result<Signal, Refused> {
        let current = self.current(now).ok_or(Refused::NoSignal)?;
        if current.id != id {
            return Err(Refused::Stale);
        }
        self.guard(now)?;
        Ok(current.signal)
    }
}

impl<H> Displays<H> {
    fn watched(&mut self, id: DisplayId) -> Option<&mut Watch> {
        self.get_mut(id)
            .filter(|d| d.takeover && d.is_live())
            .map(|d| &mut d.takeover_watch)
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

    /// The Viewer stopped showing display `id`.
    pub fn note_viewer_left(&mut self, id: DisplayId, switched: bool) {
        if let Some(w) = self.watched(id) {
            w.viewer_left(switched);
        }
    }

    /// The Viewer shows display `id` again.
    pub fn note_viewer_back(&mut self, id: DisplayId, at: Instant) {
        if let Some(w) = self.watched(id) {
            w.viewer_back(at);
        }
    }

    /// A Done Signal no wait has heard yet, past the guard, during a
    /// Takeover.
    pub fn take_done_signal(&mut self, id: DisplayId, now: Instant) -> Option<Current> {
        self.watched(id)?.take(now)
    }

    /// The Done Signal that stands on display `id` now, heard or not.
    pub fn done_signal(&self, id: DisplayId, now: Instant) -> Option<Current> {
        self.get(id)
            .filter(|d| d.takeover && d.is_live())
            .and_then(|d| d.takeover_watch.current(now))
    }

    /// The agent saw its step done after hearing Done Signal `signal` and
    /// ends the Takeover itself, as the hand-back would: its requests and
    /// waits hear the same. Refused without that signal current, or while
    /// the user holds a press or touched the display within
    /// `RESUME_GUARD`.
    pub fn agent_resume(
        &mut self,
        id: DisplayId,
        signal: u64,
        now: Instant,
    ) -> Result<(Signal, Vec<Effect>), Refused> {
        let w = self.watched(id).ok_or(Refused::NotInTakeover)?;
        let signal = w.may_resume(signal, now)?;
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
        w.viewer_left(false);
        assert_eq!(signal(&w, t), Some(Signal::ViewerClosed));
        w.viewer_back(t + secs(1));
        assert_eq!(w.current(t + secs(1)), None);
        w.viewer_left(true);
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
        w.viewer_left(false);
        let heard = w.take(t + secs(30)).unwrap();
        assert_eq!(heard.signal, Signal::ViewerClosed);
        w.viewer_back(t + secs(40));
        assert_eq!(w.current(t + secs(40)), None, "no idle from the old input");
        assert_eq!(w.take(t + secs(40)), None);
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
        assert_eq!(w.take(t + secs(60)), None);
        // The release starts the quiet.
        w.press(t + secs(60), false);
        assert_eq!(w.current(t + secs(70)), None);
        let idle = w.current(t + secs(60) + IDLE_DONE).unwrap();
        assert_eq!(idle.signal, Signal::Idle);
        // The Viewer collapsing mid-press ends the hold.
        w.press(t + secs(90), true);
        w.viewer_left(false);
        assert!(!w.held, "the Viewer gone, no press reaches it");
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
        w.viewer_left(false);
        assert_eq!(w.take(t + secs(1)), None, "within the guard");
        assert_eq!(w.take(t + secs(4)), None);
        let heard = w.take(t + RESUME_GUARD).unwrap();
        assert_eq!(heard.signal, Signal::ViewerClosed);
        assert_eq!(w.may_resume(heard.id, t + RESUME_GUARD), Ok(heard.signal));
    }

    #[test]
    fn each_signal_wakes_one_wait() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        assert_eq!(w.take(t + IDLE_DONE).map(|c| c.signal), Some(Signal::Idle));
        assert_eq!(w.take(t + secs(40)), None, "heard already");
        assert_eq!(signal(&w, t + secs(40)), Some(Signal::Idle), "it stands");
        // A new kind of news wakes again.
        w.viewer_left(false);
        assert_eq!(
            w.take(t + secs(41)).map(|c| c.signal),
            Some(Signal::ViewerClosed)
        );
        assert_eq!(w.take(t + secs(42)), None);
        // New input, then quiet again: a new signal.
        w.input(t + secs(50));
        assert_eq!(
            w.take(t + secs(50) + IDLE_DONE).map(|c| c.signal),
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
        w.viewer_left(false);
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
        d.note_viewer_left(7, false);
        let current = d.done_signal(7, t).unwrap();
        assert_eq!(current.signal, Signal::ViewerClosed);
        assert_eq!(d.take_done_signal(7, t + secs(1)), None, "the guard");
        assert!(matches!(
            d.agent_resume(7, current.id, t + secs(1)),
            Err(Refused::RecentInput(_))
        ));
        assert!(d.get(7).unwrap().takeover, "refused: the Takeover stays");
        let Wait::Later(mut rx) = d.wait_for_control(7) else {
            panic!("a Takeover waits");
        };
        assert_eq!(d.take_done_signal(7, t + secs(6)), Some(current));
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
        d.note_viewer_left(7, false);
        let heard = d.take_done_signal(7, t + secs(6)).unwrap();
        assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
        d.answer(7, Kind::Control, None, Answer::Keep).unwrap();
        assert!(d.get(7).unwrap().takeover);
        let later = t + secs(60);
        assert_eq!(d.done_signal(7, later), None, "Keep withdraws the signal");
        assert_eq!(
            d.agent_resume(7, heard.id, later),
            Err(Refused::NoSignal),
            "the heard signal can't end the Takeover after Keep"
        );
        // Neither the old quiet nor the Viewer leaving again issues one.
        d.note_viewer_back(7, later);
        d.note_viewer_left(7, false);
        assert_eq!(d.done_signal(7, later + IDLE_DONE), None);
        assert_eq!(d.take_done_signal(7, later + IDLE_DONE), None);
        // Fresh input on the display, then quiet: a new signal, a new id.
        let back = later + secs(1);
        d.note_takeover_input(7, back);
        assert_eq!(d.done_signal(7, back + secs(1)), None);
        let fresh = d.done_signal(7, back + IDLE_DONE).unwrap();
        assert_eq!(fresh.signal, Signal::Idle);
        assert_ne!(fresh.id, heard.id);
        assert!(d.agent_resume(7, fresh.id, back + IDLE_DONE).is_ok());
    }

    #[test]
    fn a_new_takeover_starts_a_new_watch_with_new_ids() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, false);
        let old = d.done_signal(7, t).unwrap();
        d.end_takeover(7);
        d.begin_takeover(7);
        assert_eq!(d.done_signal(7, t + secs(60)), None);
        assert_eq!(d.take_done_signal(7, t + secs(60)), None);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, false);
        let new = d.done_signal(7, t).unwrap();
        assert_ne!(new.id, old.id, "an id from an old Takeover never matches");
    }

    #[test]
    fn notes_outside_a_takeover_change_nothing() {
        let t = Instant::now();
        let mut d = displays();
        d.note_takeover_input(7, t);
        d.note_takeover_press(7, t, true);
        d.note_viewer_left(7, false);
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
