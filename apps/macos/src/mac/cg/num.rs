//! Checked and saturating conversions at the FFI edge, where CoreGraphics
//! counts in `u32` and `i32` and Rust sizes in `usize`.

use std::time::Duration;

/// A buffer's length as the `u32` a C API takes. Saturates: no buffer here
/// comes near 4 GiB.
pub(crate) fn buffer_len_u32(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// A buffer's length as the `i32` a C API takes. Saturates: no buffer here
/// comes near 2 GiB.
pub(crate) fn buffer_len_i32(len: usize) -> i32 {
    i32::try_from(len).unwrap_or(i32::MAX)
}

/// A length or count a C call returned, None for its negative failure value.
pub(crate) fn nonneg(returned: i32) -> Option<usize> {
    usize::try_from(returned).ok()
}

/// Milliseconds of `span`, saturating at `u64::MAX` (584 million years).
pub(crate) fn millis(span: Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}

/// This process's id as the `pid_t` that macOS APIs take.
pub(crate) fn own_pid() -> i32 {
    i32::try_from(std::process::id()).expect("a macOS pid is a positive pid_t (i32)")
}

/// `value` as a whole number of points, truncated toward zero. Saturates at
/// the `i32` range and maps NaN to 0, as a float cast does.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a saturating float-to-int cast is the intent; display coordinates are far inside i32"
)]
pub(crate) fn trunc_i32(value: f64) -> i32 {
    value as i32
}

/// `value` as a whole number of points, truncated toward zero. Saturates at
/// the `i64` range and maps NaN to 0, as a float cast does.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a saturating float-to-int cast is the intent; window coordinates are far inside i64"
)]
pub(crate) fn trunc_i64(value: f64) -> i64 {
    value as i64
}

/// `value` as a whole number of points, truncated toward zero. Negative
/// values and NaN give 0 and large ones saturate, as a float cast does.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a saturating float-to-int cast is the intent; sizes are non-negative and far inside u32"
)]
pub(crate) fn trunc_u32(value: f64) -> u32 {
    value as u32
}
