//! The engine's monotonic clock: time since the first reading in this
//! process, for touch-scroll timing and the DDI remount guard.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Time since this process first asked.
pub(crate) fn monotonic_now() -> Duration {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed()
}
