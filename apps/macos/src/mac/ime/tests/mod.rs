mod delivery;
mod handback;
mod setup;

use super::desk::{Desk, Watch, send_keys};
use super::idle::RECENT_POSTS;

use super::Typed;
use crate::keychord::KeyChord;
use crate::mac::real_input::ObserverToken;
use agent_screen_model::ime::resolve_user_idle;
use std::time::Duration;

use agent_screen_model::ime::{
    BORROW_DEADLINE, BORROW_LONGEST, BORROW_PER_KEY, KEY_UP_SETTLE, MAX_BORROW_KEYS,
};

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// How long the user had been idle when the script's clock started.
const QUIET_BEFORE: f64 = 5.0;

/// A scripted Mac. Its clock moves only when the borrow sleeps or reads
/// the focus; the user's keys, untapped HID gestures, and other agents'
/// posts come at set times on it.
#[derive(Default)]
struct Script {
    clock: Duration,
    /// What one focus read costs.
    focus_read: Duration,
    /// The idle timer's last reset.
    reset_at: Option<Duration>,
    /// `POSTED`: Agent Screen's recent posts (oldest first).
    posted: Vec<(Duration, f64)>,
    /// The input observer watches, with outage `[dies, recovers)`.
    watching: bool,
    observer_dies_at: Option<Duration>,
    observer_recovers_at: Option<Duration>,
    /// `real_input::user_input_seq` and when the last event was noted.
    seq: u64,
    seen_at: Option<Duration>,
    /// Contamination-free counter for untapped gesture/tablet HID events.
    untapped_counter: u64,
    /// When the user presses or releases a key (tapped by observer/hold).
    user_keys: Vec<Duration>,
    /// When the user makes an untapped HID gesture (such as a trackpad
    /// pinch): increments `untapped_counter` without touching `seq`.
    untapped_hid: Vec<Duration>,
    /// Auto or YOLO armed the hold: it swallows the user's keys.
    hold: bool,
    hold_dies_at: Option<Duration>,
    held_since: Option<Duration>,
    /// Other agents post to their apps this often, noting each post.
    others_post_every: Option<Duration>,
    others_next: Duration,
    stop_at: Option<Duration>,
    revoked_at: Option<Duration>,
    mode_changed_at: Option<Duration>,
    focus_lost_at: Option<Duration>,
    secure_at: Option<Duration>,
    /// The screen locks (or the Mac sleeps, or the session switches)
    /// with no notification seen yet: only the live read knows.
    paused_at: Option<Duration>,
    /// The borrow's own posts: when, and down or up.
    posts: Vec<(Duration, bool)>,
}

impl Script {
    fn observer_state(&self) -> Option<ObserverToken> {
        if !self.watching {
            return None;
        }
        match (self.observer_dies_at, self.observer_recovers_at) {
            (Some(dies), Some(recovers)) if self.clock >= recovers => {
                let _ = dies;
                Some(ObserverToken::for_test(3))
            }
            (Some(dies), _) if self.clock >= dies => None,
            _ => Some(ObserverToken::for_test(1)),
        }
    }

    fn observer_runs(&self) -> bool {
        self.observer_state().is_some()
    }

    fn hold_runs(&self) -> bool {
        self.hold && self.hold_dies_at.is_none_or(|at| self.clock < at)
    }

    /// `ime::user_idle` over the script's timer, observer and posts.
    fn idle(&self) -> f64 {
        let now = self.clock.as_secs_f64();
        let since = |at: Option<Duration>| match at {
            Some(at) => now - at.as_secs_f64(),
            None => QUIET_BEFORE + now,
        };
        let posts: Vec<(f64, f64)> = self
            .posted
            .iter()
            .map(|&(at, before)| (now - at.as_secs_f64(), before))
            .collect();
        resolve_user_idle(
            since(self.reset_at),
            self.observer_runs().then(|| since(self.seen_at)),
            &posts,
        )
    }

    /// `ime::note_posted`, then the post's reset of the idle timer.
    fn note_and_post(&mut self) {
        let before = self.idle();
        self.posted.push((self.clock, before));
        if self.posted.len() > RECENT_POSTS {
            self.posted.remove(0);
        }
        self.reset_at = Some(self.clock);
    }

    /// One tapped event of the user's, now.
    fn user_key(&mut self) {
        self.reset_at = Some(self.clock);
        if self.hold_runs() {
            // Swallowed: the observer never sees it, the hold notes it.
            self.held_since.get_or_insert(self.clock);
        } else if !self.observer_runs() {
            return;
        }
        self.seq += 1;
        self.seen_at = Some(self.clock);
    }

    /// One untapped HID event (trackpad gesture), now.
    fn untapped(&mut self) {
        self.reset_at = Some(self.clock);
        self.untapped_counter += 1;
    }

    /// Move the clock, with what happens meanwhile in its order.
    fn advance(&mut self, by: Duration) {
        let to = self.clock + by;
        loop {
            let user = self.user_keys.first().copied().filter(|at| *at <= to);
            let hid = self.untapped_hid.first().copied().filter(|at| *at <= to);
            let other = self
                .others_post_every
                .map(|_| self.others_next)
                .filter(|at| *at <= to);
            let next = [user, hid, other].into_iter().flatten().min();
            let Some(at) = next else {
                break;
            };
            self.clock = at;
            if user == Some(at) {
                self.user_keys.remove(0);
                self.user_key();
            } else if hid == Some(at) {
                self.untapped_hid.remove(0);
                self.untapped();
            } else {
                self.note_and_post();
                self.others_next = at + self.others_post_every.unwrap_or_default();
            }
        }
        self.clock = to;
    }

    /// The borrow's `Watch`, read as `type_keys` reads it.
    fn watch(&self, mode: agent_screen_model::autonomy::Mode) -> Watch {
        let hold_id = (mode.acts() && self.hold).then_some(1);
        Watch {
            yolo: hold_id.is_some() && mode == agent_screen_model::autonomy::Mode::Yolo,
            hold_id,
            started_token: self
                .observer_state()
                .expect("a borrow starts only while the observer watches"),
            started_seq: self.seq,
            started_untapped: self.untapped_counter,
        }
    }

    fn downs(&self) -> Vec<Duration> {
        let downs = self.posts.iter().filter(|(_, down)| *down);
        downs.map(|(at, _)| *at).collect()
    }
}

impl Desk for Script {
    fn now(&mut self) -> Duration {
        self.clock
    }

    fn stop_pressed(&mut self) -> bool {
        self.stop_at.is_some_and(|at| self.clock >= at)
    }

    fn revoked(&mut self) -> bool {
        self.revoked_at.is_some_and(|at| self.clock >= at)
    }

    fn mode_changed(&mut self) -> bool {
        self.mode_changed_at.is_some_and(|at| self.clock >= at)
    }

    fn grace_over(&mut self) -> bool {
        if !self.hold_runs() {
            // Simulate hard-timeout releasing the hold and clearing grace state.
            return false;
        }
        let grace = ms(agent_screen_model::user_activity::HELD_GRACE_MS);
        self.held_since
            .is_some_and(|since| self.clock >= since + grace)
    }

    fn holding(&mut self) -> bool {
        self.hold_runs() && self.held_since.is_some()
    }

    fn hold_active(&mut self) -> bool {
        self.hold_runs()
    }

    fn observer_token(&mut self) -> Option<ObserverToken> {
        self.observer_state()
    }

    fn user_input_seq(&mut self) -> u64 {
        self.seq
    }

    fn untapped_hid_counter(&mut self) -> u64 {
        self.untapped_counter
    }

    fn focused(&mut self) -> bool {
        self.advance(self.focus_read);
        self.focus_lost_at.is_none_or(|at| self.clock < at)
    }

    fn secure_input(&mut self) -> bool {
        self.secure_at.is_some_and(|at| self.clock >= at)
    }

    fn session_paused(&mut self) -> bool {
        self.paused_at.is_some_and(|at| self.clock >= at)
    }

    fn post(&mut self, _chord: &KeyChord, down: bool) {
        self.note_and_post();
        self.posts.push((self.clock, down));
    }

    fn sleep(&mut self, time: Duration) {
        self.advance(time);
    }
}

fn keys(count: usize) -> Vec<KeyChord> {
    let key = KeyChord {
        code: 0,
        modifiers: Default::default(),
    };
    vec![key; count]
}

use agent_screen_model::autonomy::Mode;

fn run(script: &mut Script, count: usize, mode: Mode) -> Typed {
    let watch = script.watch(mode);
    send_keys(script, &keys(count), watch)
}

/// The observer watches, and other agents note a post every 10 ms.
fn watched() -> Script {
    Script {
        watching: true,
        others_post_every: Some(ms(10)),
        ..Script::default()
    }
}
