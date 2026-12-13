//! Checked conversions for loosely typed JSON numbers and pixel math, so
//! call sites never write a bare narrowing `as` cast.

use crate::model::DisplayId;
use std::time::Duration;

/// A JSON integer as a `u32` id (display, window, pid). Out-of-range
/// values map to `u32::MAX`, which names nothing, instead of wrapping onto
/// a real id.
pub(crate) fn id32(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// A JSON integer as a display id; see [`id32`].
pub(crate) fn display_id(v: i64) -> DisplayId {
    id32(v)
}

/// A JSON integer as a `u64` id; negative values map to `u64::MAX`.
pub(crate) fn id64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(u64::MAX)
}

/// A JSON integer as a process id; out-of-range values map to `i32::MAX`.
pub(crate) fn pid(v: i64) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

/// A JSON integer as a non-negative count; negative values map to `0`.
pub(crate) fn count(v: i64) -> usize {
    usize::try_from(v).unwrap_or(0)
}

/// A JSON integer as non-negative milliseconds; negative values map to `0`.
pub(crate) fn ms(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// This process's id as the `i32` the system APIs use.
pub(crate) fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(i32::MAX)
}

/// Whole milliseconds in `d`, saturating at `u64::MAX`.
pub(crate) fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Seconds as whole milliseconds; negative or NaN input gives `0`.
pub(crate) fn secs_to_ms(seconds: f64) -> u64 {
    float_to_u64(seconds * 1000.0)
}

/// A pixel or point value rounded to the nearest integer. Screen
/// coordinates stay far inside `i64`, and a float-to-int `as` cast
/// saturates, so no value wraps.
pub(crate) fn px(v: f64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "screen coordinates are far inside i64 and `as` saturates"
    )]
    let n = v.round() as i64;
    n
}

/// A non-negative pixel extent rounded to `u32`; negative or NaN gives `0`.
pub(crate) fn px_u32(v: f64) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pixel extents are small and `as` saturates at the bounds"
    )]
    let n = v.round() as u32;
    n
}

/// A non-negative pixel extent rounded to `usize`; negative gives `0`.
pub(crate) fn px_usize(v: f64) -> usize {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pixel extents are small and `as` saturates at the bounds"
    )]
    let n = v.round() as usize;
    n
}

/// A non-negative float as `u64`, saturating at the bounds.
pub(crate) fn float_to_u64(v: f64) -> u64 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "`as` saturates at 0 and u64::MAX, which is the wanted clamp"
    )]
    let n = v.round() as u64;
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_range_ids_do_not_wrap_onto_real_ones() {
        assert_eq!(id32(-1), u32::MAX);
        assert_eq!(id32(i64::from(u32::MAX) + 1), u32::MAX);
        assert_eq!(id32(7), 7);
        assert_eq!(id64(-5), u64::MAX);
        assert_eq!(pid(i64::MAX), i32::MAX);
        assert_eq!(count(-3), 0);
        assert_eq!(ms(-3), 0);
    }

    #[test]
    fn pixel_math_rounds_and_saturates() {
        assert_eq!(px(1.5), 2);
        assert_eq!(px(-1.4), -1);
        assert_eq!(px_u32(-4.0), 0);
        assert_eq!(px_usize(f64::NAN), 0);
        assert_eq!(secs_to_ms(0.25), 250);
        assert_eq!(secs_to_ms(-1.0), 0);
        assert_eq!(millis(Duration::from_secs(2)), 2000);
    }
}
