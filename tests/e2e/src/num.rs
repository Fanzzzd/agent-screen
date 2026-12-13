//! Numeric conversions the scripts need. Each helper holds the one cast
//! that makes it work, with the reason it is safe here.

/// `v` rounded to the nearest whole number. Screen coordinates are far
/// below `i64::MAX`, and a float-to-int `as` cast saturates (NaN is 0).
#[expect(
    clippy::cast_possible_truncation,
    reason = "float-to-int casts saturate, and screen coordinates are far inside the i64 range"
)]
pub fn round_i64(v: f64) -> i64 {
    v.round() as i64
}

/// `v` with its fraction dropped. Same range argument as [`round_i64`].
#[expect(
    clippy::cast_possible_truncation,
    reason = "float-to-int casts saturate, and screen coordinates are far inside the i64 range"
)]
pub fn trunc_i64(v: f64) -> i64 {
    v as i64
}

/// `v` as a count, 0 when negative or NaN.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "float-to-int casts saturate, and the negative case is clamped first"
)]
pub fn count_usize(v: f64) -> usize {
    v.max(0.0) as usize
}

/// `n` as a float for ratios and timings; a loss above 2^53 does not matter there.
#[expect(
    clippy::cast_precision_loss,
    reason = "ratios and timings stay far below 2^53"
)]
pub fn f64_from_i64(n: i64) -> f64 {
    n as f64
}

/// `n` as a float for ratios and timings; a loss above 2^53 does not matter there.
#[expect(
    clippy::cast_precision_loss,
    reason = "ratios and timings stay far below 2^53"
)]
pub fn f64_from_u64(n: u64) -> f64 {
    n as f64
}

/// `n` as a float for ratios and timings; a loss above 2^53 does not matter there.
#[expect(
    clippy::cast_precision_loss,
    reason = "ratios and timings stay far below 2^53"
)]
pub fn f64_from_usize(n: usize) -> f64 {
    n as f64
}

/// A process id as the signed type `libc::kill` takes. Real pids are far
/// below `i32::MAX`; a value past it maps to `i32::MAX`, which names no
/// process.
pub fn pid_i32(pid: u32) -> i32 {
    i32::try_from(pid).unwrap_or(i32::MAX)
}

/// `v` with its fraction dropped, 0 when negative or NaN.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "float-to-int casts saturate, and the negative case is clamped first"
)]
pub fn trunc_u64(v: f64) -> u64 {
    v.max(0.0) as u64
}

/// Whether two coordinates in points are the same place: window frames are
/// whole or half points, so a hundredth of a point separates them cleanly.
pub fn same_pt(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}
