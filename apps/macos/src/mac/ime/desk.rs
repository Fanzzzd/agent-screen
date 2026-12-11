use super::borrow::target_focused_with;
use super::idle::{commit_posted, prepare_post_idle, untapped_hid_counter};
use super::source::secure_input;
use super::{STOP, STOP_REVOKED, STOP_USER, Typed};
use crate::keychord::KeyChord;
use crate::mac::ax;
use crate::mac::real_input::ObserverToken;
use crate::model::WindowTarget;
use agent_screen_model::ime::{
    BorrowCheck, BorrowStop, KEY_HELD, TouchSigns, key_up_wait, user_touched,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventTapLocation};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

/// What a borrow's keys read and do: macOS in the app, a script in tests.
pub(super) trait Desk {
    /// On a monotonic clock.
    fn now(&mut self) -> Duration;
    /// The display entered Takeover or ended.
    fn cancelled(&mut self) -> bool {
        false
    }
    /// The user pressed the Input Bar's Stop, menu Stop, or Stop chord.
    fn stop_pressed(&mut self) -> bool;
    /// The screen locked, the Mac slept, or the session was switched out.
    fn revoked(&mut self) -> bool;
    /// Read `(stop_pressed, revoked)` from one atomic load when available so a
    /// `STOP_USER` transition arriving between two reads is never missed.
    fn stop_flags(&mut self) -> (bool, bool) {
        (self.stop_pressed(), self.revoked())
    }
    /// The user changed Autonomy Mode away from the mode this borrow started under.
    fn mode_changed(&mut self) -> bool;
    /// YOLO's grace after the user's first held key is over.
    fn grace_over(&mut self) -> bool;
    /// The armed hold holds a key or press of the user's.
    fn holding(&mut self) -> bool;
    /// The armed hold (when required) is still armed and enabled.
    fn hold_active(&mut self) -> bool;
    /// Atomically read `(hold_active, grace_over, holding)` under one lock when
    /// available so watchdog expiry cannot leave `hold_lost == false` while
    /// `grace_over == false`.
    fn hold_status(&mut self) -> (bool, bool, bool) {
        (self.hold_active(), self.grace_over(), self.holding())
    }
    /// The observer's continuous-watching token, or None when down.
    fn observer_token(&mut self) -> Option<ObserverToken>;
    /// The observer's count of the user's tapped events.
    fn user_input_seq(&mut self) -> u64;
    /// Contamination-free counter of untapped HID gesture/tablet events.
    fn untapped_hid_counter(&mut self) -> u64;
    /// The agent's target window (both PID and window) has keyboard focus.
    fn focused(&mut self) -> bool;
    /// Secure input is on, and the Autonomy Mode doesn't type past it.
    fn secure_input(&mut self) -> bool;
    /// Read live: the screen is locked, the user's displays sleep, or
    /// another session is in front. Stops the borrow as a revocation.
    fn session_paused(&mut self) -> bool {
        false
    }
    /// Prepare pre-post idle bookkeeping BEFORE the final lock-free Stop /
    /// user-touch checks so posting never acquires `POSTED` or reads HID
    /// counters after Stop has already been checked.
    fn prepare_post(&mut self) -> f64 {
        0.0
    }
    /// Send one key event to the front app.
    fn post(&mut self, chord: &KeyChord, down: bool);
    /// Send one key event using the pre-computed `idle` from `prepare_post`.
    fn post_prepared(&mut self, chord: &KeyChord, down: bool, _idle: f64) {
        self.post(chord, down);
    }
    /// Atomically inspect hold status and run `authorize` right before posting
    /// a key-down event (on macOS, holding `armed_hold::STATE` across
    /// authorization and `CGEvent::post` so hold teardown cannot win the gap).
    fn try_post_key_down(
        &mut self,
        chord: &KeyChord,
        idle: f64,
        _sent: usize,
        mut authorize: impl FnMut(&mut Self, bool, bool, bool) -> Option<Typed>,
    ) -> Result<(), Typed> {
        let (hold_active, grace_over, holding) = self.hold_status();
        if let Some(stop) = authorize(self, hold_active, grace_over, holding) {
            return Err(stop);
        }
        self.post_prepared(chord, true, idle);
        Ok(())
    }
    fn sleep(&mut self, time: Duration);
}

/// How a borrow watches for the user, fixed before admission.
#[derive(Clone, Copy)]
pub(super) struct Watch {
    /// YOLO with the hold armed: the user's keys are held and the grace
    /// ends the borrow.
    pub(super) yolo: bool,
    /// Auto or YOLO armed the hold with this id.
    pub(super) hold_id: Option<u64>,
    /// The input observer's token captured before admission. Any change
    /// (disable, timeout, or recovery) means an observation gap occurred.
    pub(super) started_token: ObserverToken,
    /// Its count of the user's tapped events then.
    pub(super) started_seq: u64,
    /// CoreGraphics counter of untapped HID gesture/tablet events then.
    pub(super) started_untapped: u64,
}

pub(super) fn check_setup_stop(desk: &mut impl Desk, watch: Watch) -> Option<BorrowStop> {
    // Run WindowServer IPC checks (secure input, observer token, untapped HID
    // counter) BEFORE atomically sampling `(hold_active, grace_over, holding)`
    // and lock-free atomics (`user_input_seq`, single-load `STOP`), so a
    // watchdog expiry during `untapped_hid_counter()` is always observed in
    // `hold_lost` / `grace_over`.
    let secure_input = desk.secure_input();
    let paused = desk.session_paused();
    let observer_lost = desk.observer_token() != Some(watch.started_token);
    let untapped_now = desk.untapped_hid_counter();
    let (hold_active, grace_over, holding) = if watch.hold_id.is_some() {
        desk.hold_status()
    } else {
        (true, false, false)
    };
    let hold_lost = watch.hold_id.is_some() && !hold_active;
    let touched = user_touched(TouchSigns {
        grace_over: watch.yolo.then_some(grace_over),
        holding: watch.hold_id.is_some() && holding,
        seq_at_start: watch.started_seq,
        seq_now: desk.user_input_seq(),
        untapped_at_start: watch.started_untapped,
        untapped_now,
    });
    let (stop_pressed, revoked) = desk.stop_flags();
    BorrowCheck {
        stop_pressed,
        revoked: revoked || paused,
        mode_changed: desk.mode_changed(),
        touched,
        observer_lost,
        hold_lost,
        focused: true,
        secure_input,
        elapsed: desk.now(),
    }
    .stop()
}

/// Send `keys` one by one, each paced to `BORROW_PER_KEY`, and stop before
/// the next the moment Takeover or `BorrowCheck` says why.
pub(super) fn send_keys(desk: &mut impl Desk, keys: &[KeyChord], watch: Watch) -> Typed {
    let started = desk.now();
    for (sent, chord) in keys.iter().enumerate() {
        if desk.cancelled() {
            return Typed::Cancelled(sent);
        }
        let key_start = desk.now();
        // Run pre-post idle bookkeeping FIRST, then WindowServer IPC checks
        // (focus, secure input, observer token, untapped HID counter), and
        // FINALLY atomically verify hold status + lock-free atomics
        // (`cancelled`, `user_input_seq`, single atomic `STOP` load, mode,
        // elapsed) while holding `armed_hold::STATE` across key-down post.
        let post_idle = desk.prepare_post();
        let focused = desk.focused();
        let secure_input = desk.secure_input();
        let paused = desk.session_paused();
        let observer_lost = desk.observer_token() != Some(watch.started_token);
        let untapped_now = desk.untapped_hid_counter();
        if let Err(stop) = desk.try_post_key_down(
            chord,
            post_idle,
            sent,
            |desk, hold_active, grace_over, holding| {
                if desk.cancelled() {
                    return Some(Typed::Cancelled(sent));
                }
                let hold_lost = watch.hold_id.is_some() && !hold_active;
                let touched = user_touched(TouchSigns {
                    grace_over: watch.yolo.then_some(grace_over),
                    holding: watch.hold_id.is_some() && holding,
                    seq_at_start: watch.started_seq,
                    seq_now: desk.user_input_seq(),
                    untapped_at_start: watch.started_untapped,
                    untapped_now,
                });
                let (stop_pressed, revoked) = desk.stop_flags();
                let check = BorrowCheck {
                    stop_pressed,
                    revoked: revoked || paused,
                    mode_changed: desk.mode_changed(),
                    touched,
                    observer_lost,
                    hold_lost,
                    focused,
                    secure_input,
                    elapsed: desk.now().saturating_sub(started),
                };
                check.stop().map(|why| Typed::stopped(why, sent))
            },
        ) {
            return stop;
        }
        desk.sleep(KEY_HELD);
        desk.post(chord, false);
        let into_key = desk.now().saturating_sub(key_start);
        desk.sleep(key_up_wait(into_key));
    }
    Typed::All
}

/// The user's Mac during a borrow.
pub(super) struct Mac {
    pub(super) clock: Instant,
    /// The agent's target window.
    pub(super) target: WindowTarget,
    /// Active armed-hold id when running under Auto or YOLO.
    pub(super) hold_id: Option<u64>,
    /// Autonomy Mode that authorized this borrow (Auto or YOLO); None for Ask.
    pub(super) enforced_mode: Option<agent_screen_model::autonomy::Mode>,
    /// True once Takeover cancelled or ended this display.
    pub(super) cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    pub(super) source: Option<CFRetained<CGEventSource>>,
}

impl Mac {
    fn build_event(&self, chord: &KeyChord, down: bool) -> Option<CFRetained<CGEvent>> {
        let event = CGEvent::new_keyboard_event(self.source.as_deref(), chord.code, down)?;
        CGEvent::set_flags(Some(&event), crate::mac::input::flags(chord.modifiers));
        // Agent Screen's own: an armed hold lets it pass.
        CGEvent::set_integer_value_field(
            Some(&event),
            objc2_core_graphics::CGEventField::EventSourceUserData,
            crate::mac::real_input::TAG,
        );
        Some(event)
    }
}

impl Desk for Mac {
    fn now(&mut self) -> Duration {
        self.clock.elapsed()
    }

    fn cancelled(&mut self) -> bool {
        (self.cancelled)()
    }

    fn stop_pressed(&mut self) -> bool {
        STOP.load(Ordering::SeqCst) == STOP_USER
    }

    fn revoked(&mut self) -> bool {
        STOP.load(Ordering::SeqCst) == STOP_REVOKED
    }

    fn stop_flags(&mut self) -> (bool, bool) {
        match STOP.load(Ordering::SeqCst) {
            STOP_USER => (true, false),
            STOP_REVOKED => (false, true),
            _ => (false, false),
        }
    }

    fn mode_changed(&mut self) -> bool {
        self.enforced_mode
            .is_some_and(|mode| crate::autonomy::mode() != mode)
    }

    fn grace_over(&mut self) -> bool {
        crate::mac::armed_hold::grace_over()
    }

    fn holding(&mut self) -> bool {
        crate::mac::armed_hold::holding()
    }

    fn hold_active(&mut self) -> bool {
        self.hold_id.is_none_or(crate::mac::armed_hold::hold_active)
    }

    fn hold_status(&mut self) -> (bool, bool, bool) {
        self.hold_id
            .map_or((true, false, false), crate::mac::armed_hold::hold_status)
    }

    fn observer_token(&mut self) -> Option<ObserverToken> {
        crate::mac::real_input::observer_token()
    }

    fn user_input_seq(&mut self) -> u64 {
        crate::mac::real_input::user_input_seq()
    }

    fn untapped_hid_counter(&mut self) -> u64 {
        untapped_hid_counter()
    }

    fn focused(&mut self) -> bool {
        target_focused_with(
            ax::focused_app_pid,
            || ax::focused_window_id(self.target.pid),
            self.target.pid,
            self.target.window_id,
        )
    }

    fn secure_input(&mut self) -> bool {
        !crate::autonomy::unrestricted() && secure_input()
    }

    fn session_paused(&mut self) -> bool {
        crate::mac::activity::session_pause().is_some()
    }

    fn prepare_post(&mut self) -> f64 {
        prepare_post_idle()
    }

    fn post(&mut self, chord: &KeyChord, down: bool) {
        let idle = prepare_post_idle();
        self.post_prepared(chord, down, idle);
    }

    fn post_prepared(&mut self, chord: &KeyChord, down: bool, idle: f64) {
        let Some(event) = self.build_event(chord, down) else {
            return;
        };
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
        commit_posted(idle);
    }

    fn try_post_key_down(
        &mut self,
        chord: &KeyChord,
        idle: f64,
        sent: usize,
        mut authorize: impl FnMut(&mut Self, bool, bool, bool) -> Option<Typed>,
    ) -> Result<(), Typed> {
        // Construct the CGEvent BEFORE locking `armed_hold::STATE` so the lock
        // covers only the lock-free authorization checks and `CGEvent::post`.
        let event = self.build_event(chord, true);
        if let Some(hold_id) = self.hold_id {
            let mut stop_out = None;
            let posted = crate::mac::armed_hold::post_while_armed(
                hold_id,
                |hold_active, grace_over, holding| {
                    if let Some(stop) = authorize(self, hold_active, grace_over, holding) {
                        stop_out = Some(stop);
                        false
                    } else {
                        true
                    }
                },
                || {
                    if let Some(ev) = &event {
                        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(ev));
                    }
                },
            );
            if let Some(stop) = stop_out {
                return Err(stop);
            }
            if posted.is_err() {
                return Err(Typed::HoldLost(sent));
            }
            if event.is_some() {
                commit_posted(idle);
            }
            return Ok(());
        }
        // Even without an armed hold (Ask mode), hold `armed_hold::STATE`
        // across `authorize` + `CGEvent::post` so `stop_typing()` can never
        // race between loading `STOP` and posting the key-down event.
        let mut stop_out = None;
        crate::mac::armed_hold::with_state_lock(|| {
            if let Some(stop) = authorize(self, true, false, false) {
                stop_out = Some(stop);
                return;
            }
            if let Some(ev) = &event {
                CGEvent::post(CGEventTapLocation::SessionEventTap, Some(ev));
            }
        });
        if let Some(stop) = stop_out {
            return Err(stop);
        }
        if event.is_some() {
            commit_posted(idle);
        }
        Ok(())
    }

    fn sleep(&mut self, time: Duration) {
        thread::sleep(time);
    }
}
