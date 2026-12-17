//! Checked and saturating numeric conversions shared across `apps/macos`.
//!
//! Narrowing and float-to-integer casts live in this leaf module with their
//! invariants stated once, instead of being duplicated across subsystems.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// This process's id as the `pid_t` (`i32`) that macOS APIs take.
pub(crate) fn own_pid() -> i32 {
    i32::try_from(std::process::id()).expect("a macOS pid fits in pid_t (i32)")
}

/// Whole milliseconds in `span`, saturating at `u64::MAX` (584 million years).
pub(crate) fn millis(span: Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}

/// Whole milliseconds elapsed since `since`, saturating at `u64::MAX`.
pub(crate) fn elapsed_ms(since: Instant) -> u64 {
    millis(since.elapsed())
}

/// Whole milliseconds on a process-wide monotonic clock, saturating at `u64::MAX`.
pub(crate) fn mono_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    elapsed_ms(*START)
}

/// A buffer's length as the `u32` a C API takes, saturating at `u32::MAX`.
pub(crate) fn buffer_len_u32(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// A buffer's length as the `i32` a C API takes, saturating at `i32::MAX`.
pub(crate) fn buffer_len_i32(len: usize) -> i32 {
    i32::try_from(len).unwrap_or(i32::MAX)
}

/// A length or count a C call returned, or `None` for its negative failure value.
pub(crate) fn nonneg(returned: i32) -> Option<usize> {
    usize::try_from(returned).ok()
}

/// A screen measurement or colour component as `f32`. Values lie far inside
/// `f32` range, so narrowing loses nothing visible.
#[expect(
    clippy::cast_possible_truncation,
    reason = "screen geometry and 0..=1 components are bounded far inside f32"
)]
pub(crate) const fn to_f32(value: f64) -> f32 {
    value as f32
}

/// `value` truncated toward zero as `i32` (saturates at `i32` bounds; NaN -> 0).
#[expect(
    clippy::cast_possible_truncation,
    reason = "saturating float-to-int cast; display coordinates are far inside i32"
)]
pub(crate) fn trunc_i32(value: f64) -> i32 {
    value as i32
}

/// `value` truncated toward zero as `i64` (saturates at `i64` bounds; NaN -> 0).
#[expect(
    clippy::cast_possible_truncation,
    reason = "saturating float-to-int cast; window coordinates are far inside i64"
)]
pub(crate) fn trunc_i64(value: f64) -> i64 {
    value as i64
}

/// `value` truncated toward zero as `u32` (negative/NaN -> 0, saturates at `u32::MAX`).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturating float-to-int cast; pixel sizes are non-negative and far inside u32"
)]
pub(crate) fn trunc_u32(value: f64) -> u32 {
    value as u32
}

/// `value` truncated toward zero as `u64` (negative/NaN -> 0, saturates at `u64::MAX`).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturating float-to-int cast; durations are non-negative and far inside u64"
)]
pub(crate) fn trunc_u64(value: f64) -> u64 {
    value as u64
}

/// `value` rounded to the nearest `i64` (saturates at `i64` bounds; NaN -> 0).
pub(crate) fn round_i64(value: f64) -> i64 {
    trunc_i64(value.round())
}

/// `value` rounded to the nearest `u32` (negative/NaN -> 0, saturates at `u32::MAX`).
pub(crate) fn round_u32(value: f64) -> u32 {
    trunc_u32(value.round())
}

/// `value` rounded to the nearest `u64` (negative/NaN -> 0, saturates at `u64::MAX`).
pub(crate) fn round_u64(value: f64) -> u64 {
    trunc_u64(value.round())
}

/// `value` rounded to the nearest `usize` (negative/NaN -> 0, saturates at `usize::MAX`).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturating float-to-int cast; pixel extents are non-negative and small"
)]
pub(crate) fn round_usize(value: f64) -> usize {
    value.round() as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_and_truncation_saturate() {
        assert_eq!(round_i64(1.5), 2);
        assert_eq!(round_i64(-1.4), -1);
        assert_eq!(round_u32(-4.0), 0);
        assert_eq!(round_usize(f64::NAN), 0);
        assert_eq!(trunc_u32(-1.0), 0);
        assert_eq!(trunc_u64(-1.0), 0);
        assert_eq!(millis(Duration::from_secs(2)), 2000);
        assert_eq!(nonneg(-1), None);
        assert_eq!(nonneg(4), Some(4));
    }
}
