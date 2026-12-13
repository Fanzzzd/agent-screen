//! Rate limit for repeated phone warnings, shared by discovery, input and the
//! live frame engine.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Rate-limits repeated warnings by logical key. The first warning for a key
/// logs at once; later ones log at most once per `interval` and report how
/// many were held back in between.
pub(crate) struct WarnThrottle {
    entries: Mutex<BTreeMap<String, Held>>,
    interval: Duration,
}

struct Held {
    msg: String,
    last_at: Instant,
    suppressed: u64,
}

/// Whether a changed message text logs at once or waits for the interval.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnChange {
    LogNow,
    Wait,
}

impl WarnThrottle {
    pub(crate) const fn new(interval: Duration) -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            interval,
        }
    }

    /// Log `msg` for `key` the first time, whenever its text changes, and
    /// again once `interval` has passed.
    pub(crate) fn warn(&self, key: &str, msg: &str) {
        if let Some(suppressed) = self.check_at(key, msg, OnChange::LogNow, Instant::now()) {
            log_held(msg, suppressed);
        }
    }

    /// Log at most once per `interval` for `key` whatever the text, for
    /// per-frame paths whose message carries sizes or status codes. `msg`
    /// is only built when the warning logs.
    pub(crate) fn warn_steady(&self, key: &str, msg: impl FnOnce() -> String) {
        if let Some(suppressed) = self.check_at(key, "", OnChange::Wait, Instant::now()) {
            log_held(&msg(), suppressed);
        }
    }

    /// Forget `key`, so its next warning logs at once.
    pub(crate) fn clear(&self, key: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
    }

    /// `Some(held back since the last log)` when a warning for `key` logs at `now`.
    fn check_at(&self, key: &str, msg: &str, on_change: OnChange, now: Instant) -> Option<u64> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(held) = entries.get_mut(key) {
            let same_text = on_change == OnChange::Wait || held.msg == msg;
            if same_text && now.saturating_duration_since(held.last_at) < self.interval {
                held.suppressed += 1;
                return None;
            }
            let suppressed = held.suppressed;
            held.msg = msg.to_string();
            held.last_at = now;
            held.suppressed = 0;
            return Some(suppressed);
        }
        entries.insert(
            key.to_string(),
            Held {
                msg: msg.to_string(),
                last_at: now,
                suppressed: 0,
            },
        );
        Some(0)
    }
}

fn log_held(msg: &str, suppressed: u64) {
    if suppressed == 0 {
        log::warn!("{msg}");
    } else {
        log::warn!("{msg} (suppressed={suppressed})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warn_logs_first_change_and_after_interval_and_resets_on_clear() {
        let throttle = WarnThrottle::new(Duration::from_secs(30));
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(
            throttle.check_at("k", "err A", OnChange::LogNow, t0),
            Some(0)
        );
        assert_eq!(
            throttle.check_at("k", "err A", OnChange::LogNow, at(10)),
            None
        );
        // Message change logs at once.
        assert_eq!(
            throttle.check_at("k", "err B", OnChange::LogNow, at(11)),
            Some(1)
        );
        assert_eq!(
            throttle.check_at("k", "err B", OnChange::LogNow, at(40)),
            None
        );
        // Interval elapsed logs again.
        assert_eq!(
            throttle.check_at("k", "err B", OnChange::LogNow, at(41)),
            Some(1)
        );
        // Clearing resets suppression at once.
        throttle.clear("k");
        assert_eq!(
            throttle.check_at("k", "err B", OnChange::LogNow, at(42)),
            Some(0)
        );
    }

    #[test]
    fn warn_steady_ignores_text_and_reports_suppressed_after_interval() {
        let throttle = WarnThrottle::new(Duration::from_secs(5));
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert_eq!(throttle.check_at("p", "", OnChange::Wait, t0), Some(0));
        assert_eq!(throttle.check_at("p", "", OnChange::Wait, at(900)), None);
        assert_eq!(throttle.check_at("p", "", OnChange::Wait, at(4_999)), None);
        assert_eq!(
            throttle.check_at("p", "", OnChange::Wait, at(5_000)),
            Some(2)
        );
        assert_eq!(
            throttle.check_at("p", "", OnChange::Wait, at(10_000)),
            Some(0)
        );
        // Keys are independent.
        assert_eq!(
            throttle.check_at("q", "", OnChange::Wait, at(10_001)),
            Some(0)
        );
    }
}
