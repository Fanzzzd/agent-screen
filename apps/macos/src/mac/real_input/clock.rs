//! Decode once at capture. A replay must keep the original ordering key.
pub(crate) use agent_screen_model::viewer_gesture::Stamp;
use mach2::mach_time::mach_timebase_info;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGEvent;
use std::{sync::LazyLock, time::Duration};

pub(crate) fn now() -> Stamp {
    Stamp(Duration::from_nanos(crate::mac::input::uptime_ns()))
}

pub(super) fn ns(stamp: Stamp) -> u64 {
    u64::try_from(stamp.0.as_nanos()).unwrap_or(u64::MAX)
}

static SCALE: LazyLock<mach_timebase_info> = LazyLock::new(|| {
    let mut scale = mach_timebase_info::default();
    // SAFETY: the out parameter points to writable storage for the call.
    unsafe { mach_timebase_info(&raw mut scale) };
    scale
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
            decoded: decode(raw, tap_now),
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

fn decode(raw: u64, tap_now: Stamp) -> Result<Stamp, &'static str> {
    if SCALE.numer == 0 || SCALE.denom == 0 {
        return Err("missing_timebase");
    }
    let ticks = u128::from(raw) * u128::from(SCALE.numer) / u128::from(SCALE.denom);
    let ticks = u64::try_from(ticks).map_err(|_| "time_overflow")?;
    Stamp::resolve(
        tap_now,
        Stamp(Duration::from_nanos(raw)),
        Stamp(Duration::from_nanos(ticks)),
    )
}

#[test]
fn hardware_ticks_and_posted_timestamps_share_the_uptime_clock() {
    let before = now();
    // SAFETY: this reads the system clock and has no arguments.
    let ticks = unsafe { mach2::mach_time::mach_absolute_time() };
    let after = now();
    let stamp = decode(ticks, after).unwrap();
    assert!((ns(before).saturating_sub(1)..=ns(after)).contains(&ns(stamp)));
    assert_eq!(decode(ns(before), after), Ok(before));
}
