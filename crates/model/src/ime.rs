//! Keyboard Borrow's rules (ADR 0008): how many keys one borrow takes, how
//! they are paced, what ends it, and how long the user has left their input
//! alone when Agent Screen's own events reset the idle timer too. The
//! platform reads the clock, the idle timer and the input observer and
//! feeds them in; nothing here reads the OS.

use std::time::Duration;

/// The most keys one borrow takes.
pub const MAX_BORROW_KEYS: usize = 250;
/// Per key: the checks before it, down, up, and time for the input method
/// to update.
pub const BORROW_PER_KEY: Duration = Duration::from_millis(40);
/// What `MAX_BORROW_KEYS` take at `BORROW_PER_KEY`: the longest a healthy
/// borrow types.
pub const BORROW_LONGEST: Duration = Duration::from_secs(10);
/// When a borrow gives up. `BORROW_LONGEST` and 2 s for slow focus reads
/// and late timers, so a full borrow finishes and a stuck one still ends.
pub const BORROW_DEADLINE: Duration = Duration::from_secs(12);
/// A key stays down this long.
pub const KEY_HELD: Duration = Duration::from_millis(10);
/// After a key's up the input method gets at least this long, however
/// late the key ran.
pub const KEY_UP_SETTLE: Duration = Duration::from_millis(10);

const _: () =
    assert!(BORROW_PER_KEY.as_millis() * MAX_BORROW_KEYS as u128 == BORROW_LONGEST.as_millis());
const _: () = assert!(BORROW_LONGEST.as_millis() < BORROW_DEADLINE.as_millis());
const _: () =
    assert!(KEY_HELD.as_millis() + KEY_UP_SETTLE.as_millis() <= BORROW_PER_KEY.as_millis());

/// Whether `count` keys fit in one borrow.
pub fn fits_one_borrow(count: usize) -> bool {
    count <= MAX_BORROW_KEYS
}

/// What is left of a key's `per_key` once `key_elapsed` of it has gone.
pub fn key_sleep_remaining(key_elapsed: Duration, per_key: Duration) -> Duration {
    per_key.saturating_sub(key_elapsed)
}

/// How long to wait after a key's up, `key_elapsed` into the key: the rest
/// of `BORROW_PER_KEY`, and never less than `KEY_UP_SETTLE`.
pub fn key_up_wait(key_elapsed: Duration) -> Duration {
    key_sleep_remaining(key_elapsed, BORROW_PER_KEY).max(KEY_UP_SETTLE)
}

/// A reset of the HID idle timer this soon after Agent Screen noted a post
/// is attributed to that post. Below `KEY_HELD`, the gap between a borrow's
/// posts, so one post's reset is never taken for the next one's, and tight
/// enough that untapped HID input (such as a trackpad gesture 10 ms later)
/// is never masked.
pub const POST_DISPATCH_SLACK_SECS: f64 = 0.005;

const _: () = assert!(POST_DISPATCH_SLACK_SECS * 1000.0 < KEY_HELD.as_millis() as f64);

/// Seconds since the user last touched their input.
///
/// `raw_hid_secs` is the system's idle timer, which Agent Screen's own
/// posts reset as the user's events do. `observer_idle_secs` is the time
/// since the input observer last saw an event of the user's, None before it
/// has seen one. While the observer is down, callers pass the last event it
/// saw before it stopped. `recent_posts` is Agent
/// Screen's recent posts in chronological order (oldest first): for each,
/// how long ago it was noted and the user's idle time just before.
///
/// A HID reset at `now - raw_hid_secs` can be explained by a post noted at
/// `now - elapsed` only when the reset occurred at or after the note
/// (`raw_hid_secs <= elapsed`) and within `POST_DISPATCH_SLACK_SECS` of it.
/// A reset that predates a post (`raw_hid_secs > elapsed`) is never
/// inflated to that post's `before + elapsed`; older posts in
/// `recent_posts` are still checked, and if none matches, `raw_hid_secs`
/// stands. Whatever the observer saw always bounds the answer from above.
pub fn resolve_user_idle(
    raw_hid_secs: f64,
    observer_idle_secs: Option<f64>,
    recent_posts: &[(f64, f64)],
) -> f64 {
    let hid = recent_posts
        .iter()
        .rev()
        .find(|&&(elapsed, _)| {
            raw_hid_secs >= 0.0
                && raw_hid_secs <= elapsed
                && elapsed - raw_hid_secs <= POST_DISPATCH_SLACK_SECS
        })
        .map_or(raw_hid_secs, |&(elapsed, before)| before + elapsed);
    observer_idle_secs.map_or(hid, |seen| seen.min(hid))
}

/// The smaller of two idle readings, either of which may be missing: the
/// observer's idle in its current span, and the time since the last user
/// event it saw in any span.
pub fn min_idle(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Why a borrow ended before its last key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowStop {
    /// The user pressed Stop on the Input Bar, menu, or Stop chord.
    Halted,
    /// The screen locked, the Mac slept, or the session was switched out.
    Revoked,
    /// The user changed the Autonomy Mode while the borrow ran.
    ModeChanged,
    /// The user touched the keyboard, pointer, trackpad or tablet.
    UserTouched,
    /// The input observer stopped watching or restarted during the borrow.
    ObserverLost,
    /// The armed hold stopped protecting the user's input during the borrow.
    HoldLost,
    /// Another app or window took keyboard focus.
    FocusLost,
    /// A password field took the keyboard.
    SecureInput,
    /// `BORROW_DEADLINE` passed.
    TimeLimit,
}

/// How a borrow reads whether the user came back.
///
/// Every event type Agent Screen can post is tapped by the input observer
/// (`seq_*`), and untapped hardware gesture/tablet types are read from
/// contamination-free CoreGraphics per-type counters (`untapped_*`). Neither
/// counter is touched by Agent Screen's own posts, so no post-dispatch slack
/// or post-history ring is involved during a live borrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchSigns {
    /// YOLO with the user's keys held: whether the grace after their first
    /// held key is over. Nothing else of theirs ends the borrow.
    pub grace_over: Option<bool>,
    /// The armed hold holds a key or press of the user's.
    pub holding: bool,
    /// The input observer's count of the user's events when the borrow
    /// started admission.
    pub seq_at_start: u64,
    /// Its count now. Always compared even if the observer later went down.
    pub seq_now: u64,
    /// Contamination-free counter of untapped HID gesture/tablet events when
    /// the borrow started admission.
    pub untapped_at_start: u64,
    /// Its value now.
    pub untapped_now: u64,
}

/// Whether the user touched their input during the borrow.
pub fn user_touched(signs: TouchSigns) -> bool {
    if let Some(over) = signs.grace_over {
        return over;
    }
    signs.holding
        || signs.seq_now != signs.seq_at_start
        || signs.untapped_now != signs.untapped_at_start
}

/// What a borrow reads before each key (and during setup).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowCheck {
    pub stop_pressed: bool,
    /// The screen locked, the Mac slept, or the session was switched out.
    pub revoked: bool,
    /// The user changed the Autonomy Mode away from the mode this borrow
    /// started under.
    pub mode_changed: bool,
    pub touched: bool,
    /// The input observer stopped watching or restarted since the borrow
    /// began, leaving an unobserved gap.
    pub observer_lost: bool,
    /// The armed hold required by Auto or YOLO stopped protecting input
    /// (tap failed to re-enable or timed out).
    pub hold_lost: bool,
    /// The agent's target window still owns keyboard focus.
    pub focused: bool,
    /// Secure input is on, and the Autonomy Mode doesn't type past it.
    pub secure_input: bool,
    /// Since the first key's check.
    pub elapsed: Duration,
}

impl BorrowCheck {
    /// Why no further key goes, or None. One reason, the user's own acts
    /// first: Stop, revocation, mode change, or a touch is never reported as
    /// an outage, focus loss, or time limit.
    pub fn stop(&self) -> Option<BorrowStop> {
        if self.stop_pressed {
            Some(BorrowStop::Halted)
        } else if self.revoked {
            Some(BorrowStop::Revoked)
        } else if self.mode_changed {
            Some(BorrowStop::ModeChanged)
        } else if self.touched {
            Some(BorrowStop::UserTouched)
        } else if self.observer_lost {
            Some(BorrowStop::ObserverLost)
        } else if self.hold_lost {
            Some(BorrowStop::HoldLost)
        } else if !self.focused {
            Some(BorrowStop::FocusLost)
        } else if self.secure_input {
            Some(BorrowStop::SecureInput)
        } else if self.elapsed > BORROW_DEADLINE {
            Some(BorrowStop::TimeLimit)
        } else {
            None
        }
    }
}

/// Whether the agent's target window currently owns keyboard focus: both the
/// system-wide focused application and that app's focused window must match
/// the target, so session-level keys can never follow a different window in
/// the same process.
pub fn target_focused(
    focused_app_pid: Option<i32>,
    focused_window_id: Option<u32>,
    target_pid: i32,
    target_window_id: u32,
) -> bool {
    focused_app_pid == Some(target_pid) && focused_window_id == Some(target_window_id)
}

/// Whether the user's saved front app and saved window are confirmed back in
/// front and owning global keyboard focus after hand-back, so held keys may
/// replay instead of dropping and replies may state that their app is in front
/// again.
///
/// Checking `focused_app_now` alongside `front_now` ensures held keys never
/// replay into a non-activating panel (such as Spotlight) that owns keyboard
/// focus while the saved app still reads as frontmost.
///
/// Requiring a verified `saved_window` matching `focused_window_now` (and
/// distinct from `agent_window` when sharing `agent_pid`) ensures held keys
/// never replay into a different or unverified window when the initial window
/// lookup failed.
pub fn handback_confirmed(
    saved_front: Option<i32>,
    saved_window: Option<u32>,
    agent_pid: i32,
    agent_window: u32,
    front_now: Option<i32>,
    focused_app_now: Option<i32>,
    focused_window_now: Option<u32>,
) -> bool {
    let Some(front) = saved_front else {
        return false;
    };
    if front_now != Some(front) || focused_app_now != Some(front) {
        return false;
    }
    let Some(saved_win) = saved_window else {
        return false;
    };
    if front == agent_pid && saved_win == agent_window {
        return false;
    }
    focused_window_now == Some(saved_win)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: f64 = 0.001;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn with_no_post_the_timer_is_the_users() {
        assert!(close(resolve_user_idle(3.0, None, &[]), 3.0));
        assert!(close(resolve_user_idle(3.0, Some(3.0), &[]), 3.0));
    }

    #[test]
    fn the_observer_reports_a_key_2_ms_after_a_post() {
        // Posted at 0 after 5 s idle; the user's key at 2 ms; read at 10 ms.
        // The timer alone reads as the post's reset, while the observer saw it.
        let idle = resolve_user_idle(8.0 * MS, Some(8.0 * MS), &[(10.0 * MS, 5.0)]);
        assert!(close(idle, 8.0 * MS));
        // Read 2 ms after the post, the instant the key lands.
        let idle = resolve_user_idle(0.0, Some(0.0), &[(2.0 * MS, 5.0)]);
        assert!(close(idle, 0.0));
    }

    #[test]
    fn the_observer_s_last_event_caps_the_fallback_after_it_stops() {
        // 61 s idle, Agent Screen posted 10 ms ago, the user moved 2 ms
        // later, and the observer saw the move before its tap went down.
        // Without that event the move reads as the post (#505).
        let posts = [(10.0 * MS, 61.0)];
        assert!(close(resolve_user_idle(8.0 * MS, None, &posts), 61.01));
        let seen = min_idle(None, Some(8.0 * MS));
        assert!(close(resolve_user_idle(8.0 * MS, seen, &posts), 8.0 * MS));
    }

    #[test]
    fn min_idle_takes_the_smaller_reading_present() {
        assert_eq!(min_idle(None, None), None);
        assert_eq!(min_idle(Some(2.0), None), Some(2.0));
        assert_eq!(min_idle(None, Some(3.0)), Some(3.0));
        assert_eq!(min_idle(Some(2.0), Some(3.0)), Some(2.0));
        assert_eq!(min_idle(Some(4.0), Some(3.0)), Some(3.0));
    }

    #[test]
    fn a_posts_reset_within_slack_keeps_idle_running() {
        let idle = resolve_user_idle(9.0 * MS, Some(3.01), &[(10.0 * MS, 3.0)]);
        assert!(close(idle, 3.01));
        let idle = resolve_user_idle(5.0 * MS, Some(3.01), &[(10.0 * MS, 3.0)]);
        assert!(close(idle, 3.01));
        let idle = resolve_user_idle(1.999, None, &[(2.0, 5.0)]);
        assert!(close(idle, 7.0));
    }

    #[test]
    fn untapped_trackpad_input_10_ms_after_post_is_never_masked() {
        // Post at 0 (3 s idle), untapped trackpad gesture at 10 ms, read at 200 ms.
        // Observer didn't see the gesture, so it reports 3.2 s; raw HID is 190 ms.
        // With tight 5 ms slack, 200 - 190 = 10 ms > 5 ms, so it reads as 190 ms.
        let idle = resolve_user_idle(0.190, Some(3.2), &[(0.200, 3.0)]);
        assert!(close(idle, 0.190));
        // And 100 ms after the post, read at 200 ms.
        let idle = resolve_user_idle(0.100, Some(3.2), &[(0.200, 3.0)]);
        assert!(close(idle, 0.100));
        // And with no post at all.
        assert!(close(resolve_user_idle(0.1, Some(3.2), &[]), 0.1));
    }

    #[test]
    fn raw_greater_than_elapsed_never_inflates_past_real_input() {
        // Post sampled 5 s idle, user acted 1 ms later, post was stored at 2 ms;
        // read at 10 ms sees raw = 9 ms > elapsed = 8 ms. Must return 9 ms, not 5.008 s.
        let idle = resolve_user_idle(9.0 * MS, None, &[(8.0 * MS, 5.0)]);
        assert!(close(idle, 9.0 * MS));
        // Even with observer saying 5.01 s (untapped event), raw 9 ms wins.
        let idle = resolve_user_idle(9.0 * MS, Some(5.01), &[(8.0 * MS, 5.0)]);
        assert!(close(idle, 9.0 * MS));
    }

    #[test]
    fn a_post_that_reset_nothing_leaves_the_timer_as_it_was() {
        // 4.99 s idle at the note; 10 ms on the timer still reads 5 s.
        let idle = resolve_user_idle(5.0, None, &[(10.0 * MS, 4.99)]);
        assert!(close(idle, 5.0));
        let idle = resolve_user_idle(5.0, Some(5.0), &[(10.0 * MS, 4.99)]);
        assert!(close(idle, 5.0));
        let idle = resolve_user_idle(5.0, None, &[(10.0 * MS, 1.0)]);
        assert!(close(idle, 5.0));
    }

    #[test]
    fn a_note_between_two_posts_matches_the_first_posts_reset() {
        // Post 1 reset the timer 10.1 ms ago (5 s idle before). Post 2 was
        // noted 0.1 ms ago and hasn't landed yet: raw is 10.1 ms, which
        // doesn't match Post 2 (raw > 0.1 ms) and matches Post 1 cleanly.
        let idle = resolve_user_idle(10.1 * MS, None, &[(10.1 * MS, 5.0), (0.1 * MS, 5.01)]);
        assert!(close(idle, 5.0101));
    }

    #[test]
    fn newest_matching_post_wins_when_two_posts_are_within_slack() {
        // Post 1 at 0 ms (5 s idle), user touched at 1 ms (seen), Post 2 at
        // 2 ms (1 ms idle before) reset HID at 3 ms; read at 10 ms (raw 7 ms).
        // Both posts are within 5 ms of the reset, so newest (Post 2) wins.
        let idle = resolve_user_idle(7.0 * MS, None, &[(10.0 * MS, 5.0), (8.0 * MS, 1.0 * MS)]);
        assert!(close(idle, 9.0 * MS));
    }

    #[test]
    fn a_reset_past_slack_is_the_users() {
        let idle = resolve_user_idle(1.0 * MS, None, &[(10.0 * MS, 5.0)]);
        assert!(close(idle, 1.0 * MS));
        let idle = resolve_user_idle(4.0 * MS, None, &[(10.0 * MS, 5.0)]);
        assert!(close(idle, 4.0 * MS));
    }

    /// A borrow's posts with nobody at the keyboard: one every 10 ms, each
    /// landing `late` after its note. The idle time read before each note.
    fn idle_through_posts(observer: bool, late: f64) -> Vec<f64> {
        let base = 3.0;
        let mut recent: Vec<(f64, f64)> = Vec::new();
        let mut reset_at: Option<f64> = None;
        let mut read = Vec::new();
        for n in 0..500 {
            let now = n as f64 * 10.0 * MS;
            let raw = reset_at.map_or(base + now, |at| now - at);
            let posts: Vec<(f64, f64)> = recent
                .iter()
                .map(|&(at, before)| (now - at, before))
                .collect();
            let idle = resolve_user_idle(raw, observer.then_some(base + now), &posts);
            read.push(idle);
            recent.push((now, idle));
            if recent.len() > 8 {
                recent.remove(0);
            }
            reset_at = Some(now + late);
        }
        read
    }

    #[test]
    fn idle_time_runs_on_through_a_borrows_posts() {
        for (observer, late) in [
            (false, 0.0),
            (false, 4.0 * MS),
            (true, 0.0),
            (true, 4.0 * MS),
        ] {
            let read = idle_through_posts(observer, late);
            for (n, idle) in read.iter().enumerate() {
                let expected = 3.0 + n as f64 * 10.0 * MS;
                assert!(
                    (idle - expected).abs() < 1e-6,
                    "observer {observer}, late {late}: post {n} read {idle}, not {expected}"
                );
            }
            assert!(read.windows(2).all(|pair| pair[1] > pair[0]));
        }
    }

    #[test]
    fn a_borrow_takes_250_keys_and_no_more() {
        assert!(fits_one_borrow(0));
        assert!(fits_one_borrow(250));
        assert!(!fits_one_borrow(251));
    }

    #[test]
    fn a_key_is_paced_to_its_40_ms() {
        let per_key = BORROW_PER_KEY;
        assert_eq!(
            key_sleep_remaining(Duration::from_millis(13), per_key),
            Duration::from_millis(27)
        );
        assert_eq!(key_sleep_remaining(per_key, per_key), Duration::ZERO);
        assert_eq!(
            key_sleep_remaining(Duration::from_millis(90), per_key),
            Duration::ZERO
        );
        assert_eq!(
            key_up_wait(Duration::from_millis(13)),
            Duration::from_millis(27)
        );
        // A key that ran late still leaves the input method its settle.
        assert_eq!(key_up_wait(Duration::from_millis(35)), KEY_UP_SETTLE);
        assert_eq!(key_up_wait(Duration::from_millis(90)), KEY_UP_SETTLE);
    }

    #[test]
    fn a_full_borrow_with_slow_focus_reads_ends_before_the_deadline() {
        let mut clock = Duration::ZERO;
        for _ in 0..MAX_BORROW_KEYS {
            assert!(clock <= BORROW_DEADLINE);
            let key_start = clock;
            clock += Duration::from_millis(3) + KEY_HELD;
            clock += key_up_wait(clock.saturating_sub(key_start));
        }
        assert_eq!(clock, BORROW_LONGEST);
        let unpaced = (Duration::from_millis(3) + BORROW_PER_KEY) * MAX_BORROW_KEYS as u32;
        assert!(unpaced > BORROW_LONGEST);
    }

    fn signs() -> TouchSigns {
        TouchSigns {
            grace_over: None,
            holding: false,
            seq_at_start: 7,
            seq_now: 7,
            untapped_at_start: 42,
            untapped_now: 42,
        }
    }

    #[test]
    fn observer_count_or_untapped_hid_counter_both_detect_a_touch() {
        assert!(!user_touched(signs()));
        assert!(user_touched(TouchSigns {
            seq_now: 8,
            ..signs()
        }));
        assert!(user_touched(TouchSigns {
            untapped_now: 43,
            ..signs()
        }));
    }

    #[test]
    fn a_held_key_says_the_user_touched() {
        assert!(user_touched(TouchSigns {
            holding: true,
            ..signs()
        }));
    }

    #[test]
    fn in_yolo_only_the_grace_ends_the_borrow() {
        let typing = TouchSigns {
            grace_over: Some(false),
            holding: true,
            seq_now: 9,
            untapped_now: 45,
            ..signs()
        };
        assert!(!user_touched(typing));
        assert!(user_touched(TouchSigns {
            grace_over: Some(true),
            ..signs()
        }));
    }

    fn check() -> BorrowCheck {
        BorrowCheck {
            stop_pressed: false,
            revoked: false,
            mode_changed: false,
            touched: false,
            observer_lost: false,
            hold_lost: false,
            focused: true,
            secure_input: false,
            elapsed: Duration::from_secs(1),
        }
    }

    #[test]
    fn each_stop_has_its_own_reason() {
        assert_eq!(check().stop(), None);
        assert_eq!(
            BorrowCheck {
                stop_pressed: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::Halted)
        );
        assert_eq!(
            BorrowCheck {
                revoked: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::Revoked)
        );
        assert_eq!(
            BorrowCheck {
                mode_changed: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::ModeChanged)
        );
        assert_eq!(
            BorrowCheck {
                touched: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::UserTouched)
        );
        assert_eq!(
            BorrowCheck {
                observer_lost: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::ObserverLost)
        );
        assert_eq!(
            BorrowCheck {
                hold_lost: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::HoldLost)
        );
        assert_eq!(
            BorrowCheck {
                focused: false,
                ..check()
            }
            .stop(),
            Some(BorrowStop::FocusLost)
        );
        assert_eq!(
            BorrowCheck {
                secure_input: true,
                ..check()
            }
            .stop(),
            Some(BorrowStop::SecureInput)
        );
        assert_eq!(
            BorrowCheck {
                elapsed: BORROW_DEADLINE + Duration::from_millis(1),
                ..check()
            }
            .stop(),
            Some(BorrowStop::TimeLimit)
        );
        assert_eq!(
            BorrowCheck {
                elapsed: BORROW_DEADLINE,
                ..check()
            }
            .stop(),
            None
        );
    }

    #[test]
    fn stop_priority_reports_user_acts_before_outage_or_limits() {
        let mut c = BorrowCheck {
            stop_pressed: true,
            revoked: true,
            mode_changed: true,
            touched: true,
            observer_lost: true,
            hold_lost: true,
            focused: false,
            secure_input: true,
            elapsed: BORROW_DEADLINE * 2,
        };
        assert_eq!(c.stop(), Some(BorrowStop::Halted));
        c.stop_pressed = false;
        assert_eq!(c.stop(), Some(BorrowStop::Revoked));
        c.revoked = false;
        assert_eq!(c.stop(), Some(BorrowStop::ModeChanged));
        c.mode_changed = false;
        assert_eq!(c.stop(), Some(BorrowStop::UserTouched));
        c.touched = false;
        assert_eq!(c.stop(), Some(BorrowStop::ObserverLost));
        c.observer_lost = false;
        assert_eq!(c.stop(), Some(BorrowStop::HoldLost));
        c.hold_lost = false;
        assert_eq!(c.stop(), Some(BorrowStop::FocusLost));
        c.focused = true;
        assert_eq!(c.stop(), Some(BorrowStop::SecureInput));
        c.secure_input = false;
        assert_eq!(c.stop(), Some(BorrowStop::TimeLimit));
    }

    #[test]
    fn target_focused_requires_both_pid_and_window() {
        assert!(target_focused(Some(500), Some(20), 500, 20));
        assert!(!target_focused(Some(500), Some(10), 500, 20));
        assert!(!target_focused(Some(500), None, 500, 20));
        assert!(!target_focused(Some(100), Some(20), 500, 20));
    }

    #[test]
    fn handback_confirmed_checks_global_focus_owner_and_same_pid_window() {
        assert!(handback_confirmed(
            Some(100),
            Some(10),
            200,
            20,
            Some(100),
            Some(100),
            Some(10)
        ));
        // Different PID, unknown saved window (initial lookup failed): must NOT
        // confirm replay, whether or not another window is focused now.
        assert!(!handback_confirmed(
            Some(100),
            None,
            200,
            20,
            Some(100),
            Some(100),
            None
        ));
        assert!(!handback_confirmed(
            Some(100),
            None,
            200,
            20,
            Some(100),
            Some(100),
            Some(99)
        ));
        // Spotlight / non-activating panel owns global keyboard focus while saved
        // app is frontmost: must NOT confirm replay.
        assert!(!handback_confirmed(
            Some(100),
            Some(10),
            200,
            20,
            Some(100),
            Some(999),
            Some(10)
        ));
        assert!(!handback_confirmed(
            Some(100),
            Some(10),
            200,
            20,
            Some(100),
            None,
            Some(10)
        ));
        assert!(!handback_confirmed(
            Some(100),
            Some(10),
            200,
            20,
            Some(200),
            Some(200),
            Some(20)
        ));
        assert!(!handback_confirmed(
            Some(100),
            Some(10),
            200,
            20,
            Some(100),
            Some(100),
            Some(99)
        ));
        // Same PID: distinct user window restored and globally focused.
        assert!(handback_confirmed(
            Some(200),
            Some(10),
            200,
            20,
            Some(200),
            Some(200),
            Some(10)
        ));
        // Same PID with Spotlight owning global focus -> must NOT confirm.
        assert!(!handback_confirmed(
            Some(200),
            Some(10),
            200,
            20,
            Some(200),
            Some(999),
            Some(10)
        ));
        // Same PID, agent window still focused -> must NOT confirm.
        assert!(!handback_confirmed(
            Some(200),
            Some(10),
            200,
            20,
            Some(200),
            Some(200),
            Some(20)
        ));
        // Same PID, unknown saved window -> must NOT confirm.
        assert!(!handback_confirmed(
            Some(200),
            None,
            200,
            20,
            Some(200),
            Some(200),
            Some(10)
        ));
        // Same PID, saved window was the agent's window -> must NOT confirm.
        assert!(!handback_confirmed(
            Some(200),
            Some(20),
            200,
            20,
            Some(200),
            Some(200),
            Some(20)
        ));
        assert!(!handback_confirmed(
            None,
            None,
            200,
            20,
            Some(100),
            Some(100),
            Some(10)
        ));
    }
}
