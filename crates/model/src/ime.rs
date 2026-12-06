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

/// Without the input observer, a reset of the idle timer this soon after
/// Agent Screen noted a post is that post's. Below `KEY_HELD`, the gap
/// between a borrow's posts, so one post's reset is never taken for the
/// next one's.
pub const POST_DISPATCH_SLACK_SECS: f64 = 0.005;
/// The same while the input observer watches. It reports the user's keys,
/// presses, moves and scrolls itself, so a late reset can be given to the
/// post without missing them.
pub const OBSERVED_POST_SLACK_SECS: f64 = 0.05;

const _: () = assert!(POST_DISPATCH_SLACK_SECS * 1000.0 < KEY_HELD.as_millis() as f64);
const _: () = assert!(POST_DISPATCH_SLACK_SECS < OBSERVED_POST_SLACK_SECS);

/// Seconds since the user last touched their input.
///
/// `raw_hid_secs` is the system's idle timer, which Agent Screen's own
/// posts reset as the user's events do. `observer_idle_secs` is the time
/// since the input observer last saw an event of the user's, None while it
/// isn't watching. `last_posted` is Agent Screen's last post: how long ago
/// it was noted, and the user's idle time just before.
///
/// A reset that came with that post leaves the user's idle time running
/// from before it. Any later reset is the user's, and so is whatever the
/// observer saw.
pub fn resolve_user_idle(
    raw_hid_secs: f64,
    observer_idle_secs: Option<f64>,
    last_posted: Option<(f64, f64)>,
) -> f64 {
    let slack = if observer_idle_secs.is_some() {
        OBSERVED_POST_SLACK_SECS
    } else {
        POST_DISPATCH_SLACK_SECS
    };
    let hid = match last_posted {
        // Nothing has reset the timer since the note: the post hasn't
        // landed, or resets no timer. The user's idle time ran on.
        Some((elapsed, before)) if raw_hid_secs > elapsed => (before + elapsed).max(raw_hid_secs),
        Some((elapsed, before)) if elapsed - raw_hid_secs <= slack => before + elapsed,
        _ => raw_hid_secs,
    };
    observer_idle_secs.map_or(hid, |seen| seen.min(hid))
}

/// Why a borrow ended before its last key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowStop {
    /// The user pressed Stop on the Input Bar.
    Halted,
    /// The user touched the keyboard or pointer.
    UserTouched,
    /// Another app took keyboard focus.
    FocusLost,
    /// A password field took the keyboard.
    SecureInput,
    /// `BORROW_DEADLINE` passed.
    TimeLimit,
}

/// How a borrow reads whether the user came back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchSigns {
    /// YOLO with the user's keys held: whether the grace after their first
    /// held key is over. Nothing else of theirs ends the borrow.
    pub grace_over: Option<bool>,
    /// The armed hold holds a key or press of the user's.
    pub holding: bool,
    /// The input observer's count of the user's events when the borrow
    /// was allowed, and now. None unless it watched then and watches now.
    pub observed: Option<(u64, u64)>,
    /// The user's idle time, for when the observer can't say.
    pub idle_secs: f64,
    /// Since the borrow's first key: its checks start there without the
    /// observer.
    pub elapsed_secs: f64,
}

/// Whether the user touched their input during the borrow.
pub fn user_touched(signs: TouchSigns) -> bool {
    if let Some(over) = signs.grace_over {
        return over;
    }
    signs.holding
        || match signs.observed {
            Some((at_start, now)) => now != at_start,
            None => signs.idle_secs < signs.elapsed_secs,
        }
}

/// What a borrow reads before each key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowCheck {
    pub stop_pressed: bool,
    pub touched: bool,
    /// The agent's app still has keyboard focus.
    pub focused: bool,
    /// Secure input is on, and the Autonomy Mode doesn't type past it.
    pub secure_input: bool,
    /// Since the first key's check.
    pub elapsed: Duration,
}

impl BorrowCheck {
    /// Why no further key goes, or None. One reason, the user's own acts
    /// first: a Stop or a touch is never reported as a time limit.
    pub fn stop(&self) -> Option<BorrowStop> {
        if self.stop_pressed {
            Some(BorrowStop::Halted)
        } else if self.touched {
            Some(BorrowStop::UserTouched)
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

#[cfg(test)]
mod tests {
    use super::*;

    const MS: f64 = 0.001;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn with_no_post_the_timer_is_the_users() {
        assert!(close(resolve_user_idle(3.0, None, None), 3.0));
        assert!(close(resolve_user_idle(3.0, Some(3.0), None), 3.0));
    }

    #[test]
    fn the_observer_reports_a_key_2_ms_after_a_post() {
        // Posted at 0 after 5 s idle; the user's key at 2 ms; read at 10 ms.
        // The timer alone reads as the post's reset.
        let idle = resolve_user_idle(8.0 * MS, Some(8.0 * MS), Some((10.0 * MS, 5.0)));
        assert!(close(idle, 8.0 * MS));
        // Read 2 ms after the post, the instant the key lands.
        let idle = resolve_user_idle(0.0, Some(0.0), Some((2.0 * MS, 5.0)));
        assert!(close(idle, 0.0));
    }

    #[test]
    fn the_observer_keeps_a_post_from_reading_as_the_user() {
        // The post's reset landed at once: 3 s idle runs on.
        let idle = resolve_user_idle(9.0 * MS, Some(3.01), Some((10.0 * MS, 3.0)));
        assert!(close(idle, 3.01));
        // It landed 8 ms late, and is read then, and again much later.
        let idle = resolve_user_idle(2.0 * MS, Some(3.01), Some((10.0 * MS, 3.0)));
        assert!(close(idle, 3.01));
        let idle = resolve_user_idle(0.192, Some(3.2), Some((0.2, 3.0)));
        assert!(close(idle, 3.2));
    }

    #[test]
    fn what_the_observer_cant_see_still_counts_through_the_timer() {
        // A trackpad pinch 100 ms after the post: the observer's mask
        // leaves gestures out, the timer doesn't.
        let idle = resolve_user_idle(0.1, Some(3.2), Some((0.2, 3.0)));
        assert!(close(idle, 0.1));
        // And with no post at all.
        assert!(close(resolve_user_idle(0.1, Some(3.2), None), 0.1));
    }

    #[test]
    fn without_the_observer_a_reset_10_ms_after_the_post_is_the_users() {
        let idle = resolve_user_idle(1.0 * MS, None, Some((10.0 * MS, 5.0)));
        assert!(close(idle, 1.0 * MS));
        // Just past the slack, too.
        let idle = resolve_user_idle(4.0 * MS, None, Some((10.0 * MS, 5.0)));
        assert!(close(idle, 4.0 * MS));
    }

    #[test]
    fn without_the_observer_the_posts_own_reset_is_discounted() {
        let idle = resolve_user_idle(9.0 * MS, None, Some((10.0 * MS, 5.0)));
        assert!(close(idle, 5.01));
        // At the slack's edge.
        let idle = resolve_user_idle(5.0 * MS, None, Some((10.0 * MS, 5.0)));
        assert!(close(idle, 5.01));
        // However long ago the post was.
        let idle = resolve_user_idle(1.999, None, Some((2.0, 5.0)));
        assert!(close(idle, 7.0));
    }

    #[test]
    fn a_post_that_reset_nothing_leaves_the_timer_as_it_was() {
        // 4.99 s idle at the note; 10 ms on the timer still reads 5 s.
        let idle = resolve_user_idle(5.0, None, Some((10.0 * MS, 4.99)));
        assert!(close(idle, 5.0));
        let idle = resolve_user_idle(5.0, Some(5.0), Some((10.0 * MS, 4.99)));
        assert!(close(idle, 5.0));
        // Never less than the timer, whatever the note said.
        let idle = resolve_user_idle(5.0, None, Some((10.0 * MS, 1.0)));
        assert!(close(idle, 5.0));
    }

    #[test]
    fn a_note_between_two_posts_doesnt_read_as_the_first_posts_reset() {
        // A post reset the timer 10 ms ago, 5 s into the user's idle time.
        // The next is noted and hasn't landed: the timer reads 10 ms, the
        // note is 0.1 ms old.
        let idle = resolve_user_idle(10.0 * MS, None, Some((0.1 * MS, 5.01)));
        assert!(close(idle, 5.0101));
    }

    /// A borrow's posts with nobody at the keyboard: one every 10 ms, each
    /// landing `late` after its note. The idle time read before each note.
    fn idle_through_posts(observer: bool, late: f64) -> Vec<f64> {
        let base = 3.0;
        let mut last: Option<(f64, f64)> = None;
        let mut reset_at: Option<f64> = None;
        let mut read = Vec::new();
        for n in 0..500 {
            let now = n as f64 * 10.0 * MS;
            let raw = reset_at.map_or(base + now, |at| now - at);
            let idle = resolve_user_idle(
                raw,
                observer.then_some(base + now),
                last.map(|(at, before)| (now - at, before)),
            );
            read.push(idle);
            last = Some((now, idle));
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
            (true, 8.0 * MS),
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
    fn a_touch_between_posts_stays_read_through_later_posts() {
        // No observer. Posts every 10 ms; the user's key 7 ms after the
        // third. It is read at the next note and at every one after.
        let base = 3.0;
        let touch = 27.0 * MS;
        let mut last: Option<(f64, f64)> = None;
        let mut reset_at: Option<f64> = None;
        for n in 0..50 {
            let now = n as f64 * 10.0 * MS;
            if now > touch && reset_at.is_some_and(|at| at < touch) {
                reset_at = Some(touch);
            }
            let raw = reset_at.map_or(base + now, |at| now - at);
            let idle = resolve_user_idle(raw, None, last.map(|(at, before)| (now - at, before)));
            if now > touch {
                assert!(
                    (idle - (now - touch)).abs() < 1e-6,
                    "post {n} read {idle}, not {}",
                    now - touch
                );
            }
            last = Some((now, idle));
            reset_at = Some(now);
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
        // Each key: a 3 ms focus read, down, 10 ms, up, then the wait.
        let mut clock = Duration::ZERO;
        for _ in 0..MAX_BORROW_KEYS {
            // The check before the key reads this much.
            assert!(clock <= BORROW_DEADLINE);
            let key_start = clock;
            clock += Duration::from_millis(3) + KEY_HELD;
            clock += key_up_wait(clock - key_start);
        }
        assert_eq!(clock, BORROW_LONGEST);
        // Sleeping 40 ms on top of the read, as before, overran 10 s at
        // key 233.
        let unpaced = (Duration::from_millis(3) + BORROW_PER_KEY) * MAX_BORROW_KEYS as u32;
        assert!(unpaced > BORROW_LONGEST);
    }

    fn signs() -> TouchSigns {
        TouchSigns {
            grace_over: None,
            holding: false,
            observed: None,
            idle_secs: 5.0,
            elapsed_secs: 1.0,
        }
    }

    #[test]
    fn the_observers_count_says_the_user_touched() {
        let quiet = TouchSigns {
            observed: Some((7, 7)),
            ..signs()
        };
        assert!(!user_touched(quiet));
        assert!(user_touched(TouchSigns {
            observed: Some((7, 8)),
            ..quiet
        }));
        // The count decides, not a timer one of the borrow's own posts
        // reset late.
        assert!(!user_touched(TouchSigns {
            idle_secs: 0.002,
            ..quiet
        }));
    }

    #[test]
    fn without_the_observer_idle_time_says_the_user_touched() {
        assert!(!user_touched(signs()));
        assert!(user_touched(TouchSigns {
            idle_secs: 0.3,
            ..signs()
        }));
    }

    #[test]
    fn a_held_key_says_the_user_touched() {
        assert!(user_touched(TouchSigns {
            holding: true,
            observed: Some((7, 7)),
            ..signs()
        }));
    }

    #[test]
    fn in_yolo_only_the_grace_ends_the_borrow() {
        let typing = TouchSigns {
            grace_over: Some(false),
            holding: true,
            observed: Some((7, 9)),
            idle_secs: 0.0,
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
            touched: false,
            focused: true,
            secure_input: false,
            elapsed: Duration::from_secs(1),
        }
    }

    #[test]
    fn each_stop_has_its_own_reason() {
        assert_eq!(check().stop(), None);
        let stop_pressed = BorrowCheck {
            stop_pressed: true,
            ..check()
        };
        assert_eq!(stop_pressed.stop(), Some(BorrowStop::Halted));
        let touched = BorrowCheck {
            touched: true,
            ..check()
        };
        assert_eq!(touched.stop(), Some(BorrowStop::UserTouched));
        let unfocused = BorrowCheck {
            focused: false,
            ..check()
        };
        assert_eq!(unfocused.stop(), Some(BorrowStop::FocusLost));
        let secure = BorrowCheck {
            secure_input: true,
            ..check()
        };
        assert_eq!(secure.stop(), Some(BorrowStop::SecureInput));
        let late = BorrowCheck {
            elapsed: BORROW_DEADLINE + Duration::from_millis(1),
            ..check()
        };
        assert_eq!(late.stop(), Some(BorrowStop::TimeLimit));
        // At the deadline itself a key still goes.
        let on_time = BorrowCheck {
            elapsed: BORROW_DEADLINE,
            ..check()
        };
        assert_eq!(on_time.stop(), None);
    }

    #[test]
    fn the_users_own_acts_are_reported_first() {
        let everything = BorrowCheck {
            stop_pressed: true,
            touched: true,
            focused: false,
            secure_input: true,
            elapsed: BORROW_DEADLINE * 2,
        };
        assert_eq!(everything.stop(), Some(BorrowStop::Halted));
        let no_stop = BorrowCheck {
            stop_pressed: false,
            ..everything
        };
        assert_eq!(no_stop.stop(), Some(BorrowStop::UserTouched));
        let untouched = BorrowCheck {
            touched: false,
            ..no_stop
        };
        assert_eq!(untouched.stop(), Some(BorrowStop::FocusLost));
        let focused = BorrowCheck {
            focused: true,
            ..untouched
        };
        assert_eq!(focused.stop(), Some(BorrowStop::SecureInput));
        let plain = BorrowCheck {
            secure_input: false,
            ..focused
        };
        assert_eq!(plain.stop(), Some(BorrowStop::TimeLimit));
    }
}
