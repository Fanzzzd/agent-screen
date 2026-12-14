//! Checked conversions for loosely typed JSON numbers from the control socket,
//! so call sites never write a bare narrowing `as` cast.

use crate::model::DisplayId;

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

/// Seconds as whole milliseconds; negative or NaN input gives `0`.
pub(crate) fn secs_to_ms(seconds: f64) -> u64 {
    crate::num::round_u64(seconds * 1000.0)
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
        assert_eq!(secs_to_ms(0.25), 250);
        assert_eq!(secs_to_ms(-1.0), 0);
    }
}
