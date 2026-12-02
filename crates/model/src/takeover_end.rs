//! When a Takeover may be over without the user's hand-back (ADR 0027).
//!
//! The user often finishes the step an agent asked for, then collapses the
//! Viewer or walks away without pressing Let … Continue. A Done Signal
//! tells the agent's wait that the user may be done; it is never a
//! hand-back by itself. The agent looks, and only when it sees its step
//! done may it end the Takeover itself, and never while the user has
//! touched the display in the last `RESUME_GUARD`.
//!
//! The signals, during a Takeover:
//! - the user collapsed the Viewer, or switched it to another display,
//!   since their last input on this display;
//! - the user gave the display input, then none for `IDLE_DONE`.
//!
//! Reopening the Viewer on the display, or any input on it, withdraws a
//! signal; a new one may come later. Each signal wakes a wait once.

use crate::model::{DisplayId, Displays};
use crate::request::Effect;
use std::time::{Duration, Instant};

/// Quiet on the display, after the user's input there, that counts as a
/// Done Signal.
pub const IDLE_DONE: Duration = Duration::from_secs(20);

/// The agent may not end a Takeover within this long of the user's last
/// input on the display: they may still be at it.
pub const RESUME_GUARD: Duration = Duration::from_secs(5);

/// How long the notice that the agent went on stays under the menu bar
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

/// Why the agent may not end the Takeover itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No Takeover on a live display: the agent has control already.
    NotInTakeover,
    /// No current Done Signal: only the user can hand the display back.
    NoSignal,
    /// The user touched the display this long ago, within `RESUME_GUARD`.
    RecentInput(Duration),
}

impl Refused {
    pub fn tag(self) -> &'static str {
        match self {
            Refused::NotInTakeover => "notInTakeover",
            Refused::NoSignal => "noSignal",
            Refused::RecentInput(_) => "recentInput",
        }
    }
}

/// One Takeover's watch for Done Signals. A new Takeover starts a new one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// The user's last input on the display during the Takeover.
    last_input: Option<Instant>,
    /// The Viewer left the display since that input.
    left: Option<Signal>,
    /// A wait heard the current signal.
    heard: bool,
}

impl Watch {
    /// The user's input on the display: whatever signal there was is gone.
    pub fn input(&mut self, at: Instant) {
        self.last_input = Some(self.last_input.map_or(at, |t| t.max(at)));
        self.left = None;
        self.heard = false;
    }

    /// The Viewer stopped showing the display: collapsed, or `switched`
    /// to another one.
    pub fn viewer_left(&mut self, switched: bool) {
        if self.left.is_none() {
            self.left = Some(if switched {
                Signal::ViewerSwitched
            } else {
                Signal::ViewerClosed
            });
            self.heard = false;
        }
    }

    /// The Viewer shows the display again: the user is back to watch.
    pub fn viewer_back(&mut self) {
        self.left = None;
    }

    /// The signal that stands now, heard or not.
    pub fn current(&self, now: Instant) -> Option<Signal> {
        self.left.or_else(|| {
            self.last_input
                .filter(|t| now.saturating_duration_since(*t) >= IDLE_DONE)
                .map(|_| Signal::Idle)
        })
    }

    /// The current signal, once: a wait that hears it marks it heard, so
    /// the agent's next wait doesn't return at once with the same news.
    pub fn take(&mut self, now: Instant) -> Option<Signal> {
        let signal = self.current(now)?;
        if self.heard {
            return None;
        }
        self.heard = true;
        Some(signal)
    }

    /// Whether the agent may end the Takeover now, and on which signal.
    pub fn may_resume(&self, now: Instant) -> Result<Signal, Refused> {
        let signal = self.current(now).ok_or(Refused::NoSignal)?;
        if let Some(t) = self.last_input {
            let ago = now.saturating_duration_since(t);
            if ago < RESUME_GUARD {
                return Err(Refused::RecentInput(ago));
            }
        }
        Ok(signal)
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

    /// The Viewer stopped showing display `id`.
    pub fn note_viewer_left(&mut self, id: DisplayId, switched: bool) {
        if let Some(w) = self.watched(id) {
            w.viewer_left(switched);
        }
    }

    /// The Viewer shows display `id` again.
    pub fn note_viewer_back(&mut self, id: DisplayId) {
        if let Some(w) = self.watched(id) {
            w.viewer_back();
        }
    }

    /// A Done Signal no wait has heard yet, during a Takeover.
    pub fn take_done_signal(&mut self, id: DisplayId, now: Instant) -> Option<Signal> {
        self.watched(id)?.take(now)
    }

    /// The Done Signal that stands on display `id` now, heard or not.
    pub fn done_signal(&self, id: DisplayId, now: Instant) -> Option<Signal> {
        self.get(id)
            .filter(|d| d.takeover && d.is_live())
            .and_then(|d| d.takeover_watch.current(now))
    }

    /// The agent saw its step done after a Done Signal and ends the
    /// Takeover itself, as the hand-back would: its requests and waits
    /// hear the same. Refused without a current signal, or while the user
    /// touched the display within `RESUME_GUARD`.
    pub fn agent_resume(
        &mut self,
        id: DisplayId,
        now: Instant,
    ) -> Result<(Signal, Vec<Effect>), Refused> {
        let w = self.watched(id).ok_or(Refused::NotInTakeover)?;
        let signal = w.may_resume(now)?;
        Ok((signal, self.end_takeover(id)))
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

    #[test]
    fn no_signal_until_the_viewer_leaves_or_the_user_goes_quiet() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.current(t), None, "a Takeover alone is no signal");
        w.input(t);
        assert_eq!(w.current(t + secs(19)), None);
        assert_eq!(w.current(t + IDLE_DONE), Some(Signal::Idle));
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
        assert_eq!(w.current(t), Some(Signal::ViewerClosed));
        w.viewer_back();
        assert_eq!(w.current(t + secs(1)), None);
        w.viewer_left(true);
        assert_eq!(w.current(t + secs(1)), Some(Signal::ViewerSwitched));
        // Input after the Viewer left: it came back and the user used it.
        w.input(t + secs(2));
        assert_eq!(w.current(t + secs(3)), None);
    }

    #[test]
    fn each_signal_wakes_one_wait() {
        let t = Instant::now();
        let mut w = Watch::default();
        w.input(t);
        assert_eq!(w.take(t + IDLE_DONE), Some(Signal::Idle));
        assert_eq!(w.take(t + secs(40)), None, "heard already");
        assert_eq!(w.current(t + secs(40)), Some(Signal::Idle), "it stands");
        // A new kind of news wakes again.
        w.viewer_left(false);
        assert_eq!(w.take(t + secs(41)), Some(Signal::ViewerClosed));
        assert_eq!(w.take(t + secs(42)), None);
        // New input, then quiet again: a new signal.
        w.input(t + secs(50));
        assert_eq!(w.take(t + secs(50) + IDLE_DONE), Some(Signal::Idle));
    }

    #[test]
    fn resume_needs_a_signal_and_no_recent_input() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.may_resume(t), Err(Refused::NoSignal));
        w.input(t);
        assert_eq!(w.may_resume(t + secs(3)), Err(Refused::NoSignal));
        // Collapsed a second after the last key: the guard holds.
        w.viewer_left(false);
        assert_eq!(
            w.may_resume(t + secs(1)),
            Err(Refused::RecentInput(secs(1)))
        );
        assert_eq!(w.may_resume(t + RESUME_GUARD), Ok(Signal::ViewerClosed));
    }

    #[test]
    fn the_agents_resume_ends_the_takeover_as_the_hand_back_does() {
        let t = Instant::now();
        let mut d = displays();
        assert_eq!(d.agent_resume(7, t), Err(Refused::NotInTakeover));
        d.request_help(7, "Sign in".into(), Vec::new(), true);
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(d.agent_resume(7, t), Err(Refused::NoSignal));
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, false);
        assert_eq!(d.done_signal(7, t), Some(Signal::ViewerClosed));
        assert!(matches!(
            d.agent_resume(7, t + secs(1)),
            Err(Refused::RecentInput(_))
        ));
        assert!(d.get(7).unwrap().takeover, "refused: the Takeover stays");
        let Wait::Later(mut rx) = d.wait_for_control(7) else {
            panic!("a Takeover waits");
        };
        let (signal, effects) = d.agent_resume(7, t + secs(6)).unwrap();
        assert_eq!(signal, Signal::ViewerClosed);
        assert!(!effects.is_empty());
        assert!(!d.get(7).unwrap().takeover);
        assert!(!d.get(7).unwrap().requests.is_open(Kind::Help));
        let woken = rx.try_recv().unwrap().unwrap();
        assert_eq!(woken.resolution, Resolution::TookOver);
    }

    #[test]
    fn a_new_takeover_starts_a_new_watch() {
        let t = Instant::now();
        let mut d = displays();
        d.begin_takeover(7);
        d.note_takeover_input(7, t);
        d.note_viewer_left(7, false);
        d.end_takeover(7);
        d.begin_takeover(7);
        assert_eq!(d.done_signal(7, t + secs(60)), None);
        assert_eq!(d.take_done_signal(7, t + secs(60)), None);
    }

    #[test]
    fn notes_outside_a_takeover_change_nothing() {
        let t = Instant::now();
        let mut d = displays();
        d.note_takeover_input(7, t);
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
}
