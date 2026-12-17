//! Decode once at capture. A replay must keep the original ordering key.
//!
//! `CGEventGetTimestamp` is documented as nanoseconds since boot but can
//! carry Mach absolute ticks: both readings are kept, and the one inside
//! the capture window wins (`Stamp::resolve`).
pub(crate) use agent_screen_model::viewer_gesture::Stamp;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGEvent;
use std::{sync::LazyLock, time::Duration};

pub(crate) fn now() -> Stamp {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    }
    // SAFETY: CLOCK_UPTIME_RAW is a valid clock ID. No pointers cross the call.
    let uptime = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
    Stamp(Duration::from_nanos(uptime))
}

pub(super) fn ns(stamp: Stamp) -> u64 {
    u64::try_from(stamp.0.as_nanos()).unwrap_or(u64::MAX)
}

#[expect(
    deprecated,
    reason = "libc exposes the system timebase without a separate Mach dependency"
)]
static SCALE: LazyLock<(u32, u32)> = LazyLock::new(|| {
    let mut scale = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the out parameter points to writable storage for the call.
    if unsafe { libc::mach_timebase_info(&raw mut scale) } == 0 {
        (scale.numer, scale.denom)
    } else {
        (0, 0)
    }
});

#[derive(Clone, Copy)]
pub(crate) struct Capture {
    pub(super) raw: u64,
    pub(super) tap_now: Stamp,
    pub(crate) decoded: Result<Stamp, &'static str>,
}

impl Capture {
    pub(crate) fn read(event: &CGEvent) -> Self {
        let raw = CGEvent::timestamp(Some(event));
        let tap_now = now();
        Self {
            raw,
            tap_now,
            decoded: event_uptime_ns(raw, tap_now, *SCALE),
        }
    }
}

pub(crate) struct Held(pub(crate) CFRetained<CGEvent>, pub(crate) Option<Stamp>);

// SAFETY: each event copy is moved between tap and replay threads under
// the hold's state lock and has a single owner.
unsafe impl Send for Held {}

impl Held {
    pub(crate) fn new(copy: CFRetained<CGEvent>) -> Self {
        let stamp = Capture::read(&copy).decoded.ok();
        Self(copy, stamp)
    }
}

pub(super) fn event_uptime_ns(
    raw: u64,
    tap_now: Stamp,
    (numer, denom): (u32, u32),
) -> Result<Stamp, &'static str> {
    if numer == 0 || denom == 0 {
        return Err("missing_timebase");
    }
    let ticks = u128::from(raw) * u128::from(numer) / u128::from(denom);
    let ticks = u64::try_from(ticks).map_err(|_| "time_overflow")?;
    Stamp::resolve(
        tap_now,
        Stamp(Duration::from_nanos(raw)),
        Stamp(Duration::from_nanos(ticks)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_and_posted_nanos_share_uptime() {
        let now = Stamp(Duration::from_secs(100));
        for scale in [(125, 3), (1, 1)] {
            assert_eq!(event_uptime_ns(ns(now), now, scale), Ok(now));
            assert_eq!(
                event_uptime_ns(ns(now) + 2_000_000, now, scale),
                Err("future")
            );
            assert_eq!(
                event_uptime_ns(ns(now) - 11_000_000_000, now, scale),
                Err("expired")
            );
        }
        assert_eq!(event_uptime_ns(2_400_000_000, now, (125, 3)), Ok(now));
        assert_eq!(event_uptime_ns(2_400_048_000, now, (125, 3)), Err("future"));
        assert_eq!(
            event_uptime_ns(2_000_000_000, now, (125, 3)),
            Err("expired")
        );
    }

    #[test]
    fn measured_hand_release_delays() {
        let rows = include_str!("../../../../crates/model/src/viewer_gesture/hand_times.csv");
        let mut delays = rows
            .lines()
            .map(|row| {
                let (raw, posted) = row.split_once(',').unwrap();
                let post = Stamp(Duration::from_nanos(posted.parse().unwrap()));
                let up = event_uptime_ns(raw.parse().unwrap(), post, (125, 3)).unwrap();
                post.0.checked_sub(up.0).unwrap().as_micros()
            })
            .collect::<Vec<_>>();
        delays.sort_unstable();
        assert_eq!(delays.len(), 34);
        assert_eq!((delays[0], delays[33]), (1966, 145_411));
    }
}
