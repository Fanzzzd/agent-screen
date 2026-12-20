//! What iOS blanks in the CoreDevice video stream, shown from screenshots.
//!
//! iOS leaves secure views out of the `displayservice` stream: on the Lock
//! Screen's passcode page the Viewer showed the title, the dots and
//! Emergency / Cancel but no keypad, while the screenshot service shows the
//! keys. While the phone is locked (lockdown's `PasswordProtected`, `true`
//! only then), the session takes screenshots, finds the cells the
//! stream lacks (`agent_screen_model::hidden`) and keeps them as a
//! [`SecureOverlay`] the Viewer paints over the live picture.

use agent_screen_model::hidden::{CellRect, hidden_rects, still_diff};
use agent_screen_model::phone::visible_frame;
use idevice::IdeviceService;
use idevice::provider::IdeviceProvider;
use idevice::services::lockdown::LockdownClient;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidth,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};

use crate::phone::stream::SendPixelBuffer;

/// Columns of the comparison grid: a cell is 43 px on a 1290 px screen,
/// so one passcode key spans about 20 cells.
const COLS: usize = 30;

/// Sample every this many pixels of a cell, each way.
const SAMPLE_STEP: usize = 6;

/// A screenshot and the parts of it the stream lacks.
pub(crate) struct SecureOverlay {
    pub shot: SendPixelBuffer,
    /// Rectangles `(x, y, w, h)` in the screenshot's pixels.
    pub rects: Vec<(f32, f32, f32, f32)>,
}

/// Whether the phone is locked now, from lockdown over usbmuxd.
pub(crate) async fn is_locked(udid: &str) -> Result<bool, String> {
    let provider = super::pair::provider_for_udid(udid)
        .await
        .map_err(|e| format!("usbmuxd: {e}"))?;
    let pairing = provider
        .get_pairing_file()
        .await
        .map_err(|e| format!("pair record: {e}"))?;
    let mut lockdown = LockdownClient::connect(&provider)
        .await
        .map_err(|e| format!("lockdown connect: {e}"))?;
    lockdown
        .start_session(&pairing)
        .await
        .map_err(|e| format!("lockdown session: {e}"))?;
    let value = lockdown
        .get_value(Some("PasswordProtected"), None)
        .await
        .map_err(|e| format!("PasswordProtected: {e}"))?;
    if let Err(err) = lockdown.stop_session().await {
        tracing::debug!("ios_cd {udid}: lockdown stop_session failed: {err}");
    }
    value
        .as_boolean()
        .ok_or_else(|| "PasswordProtected is not a boolean".to_string())
}

/// Plane 0 (luma) of a `420f` buffer, locked for reading while `f` runs.
fn with_luma<R>(pb: &CVPixelBuffer, f: impl FnOnce(&[u8], usize, usize, usize) -> R) -> Option<R> {
    struct ReadLock<'a>(&'a CVPixelBuffer);
    impl Drop for ReadLock<'_> {
        fn drop(&mut self) {
            // SAFETY: matches the successful `CVPixelBufferLockBaseAddress` call below.
            unsafe {
                CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly);
            }
        }
    }

    // SAFETY: `pb` is a valid CVPixelBuffer; `_lock` unlocks it on all exit paths.
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) } != 0 {
        return None;
    }
    let _lock = ReadLock(pb);
    let base = CVPixelBufferGetBaseAddressOfPlane(pb, 0)
        .cast::<u8>()
        .cast_const();
    let (stride, w, h) = (
        CVPixelBufferGetBytesPerRowOfPlane(pb, 0),
        CVPixelBufferGetWidthOfPlane(pb, 0),
        CVPixelBufferGetHeightOfPlane(pb, 0),
    );
    (!base.is_null() && stride >= w && w > 0 && h > 0).then(|| {
        // SAFETY: the base address is locked and holds `h` rows of `stride` bytes.
        let data = unsafe { std::slice::from_raw_parts(base, stride * h) };
        f(data, stride, w, h)
    })
}

/// The parts of `shot` the stream lacks, in the screenshot's pixels, from
/// the frames just before (`before`) and after (`after`) the screenshot.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel coordinates are non-negative and far below 2^24, where f32 is exact"
)]
pub(crate) fn hidden_in(
    before: &CVPixelBuffer,
    after: &CVPixelBuffer,
    shot: &CVPixelBuffer,
) -> Vec<(f32, f32, f32, f32)> {
    let (sw, sh) = (CVPixelBufferGetWidth(shot), CVPixelBufferGetHeight(shot));
    let (fw, fh) = (CVPixelBufferGetWidth(after), CVPixelBufferGetHeight(after));
    if sw == 0
        || sh == 0
        || fw == 0
        || fh == 0
        || CVPixelBufferGetWidth(before) != fw
        || CVPixelBufferGetHeight(before) != fh
    {
        return Vec::new();
    }
    // The screen's part of the frame, which the screenshot spans whole.
    let visible = visible_frame((fw as u32, fh as u32), (sw as u32, sh as u32));
    let (kx, ky) = (visible.0 as f32 / sw as f32, visible.1 as f32 / sh as f32);
    let cell = sw as f32 / COLS as f32;
    let rows = (sh as f32 / cell).floor() as usize;
    let diff = with_luma(shot, |s, s_stride, s_w, s_h| {
        with_luma(before, |b, b_stride, f_w, f_h| {
            with_luma(after, |a, a_stride, _, _| {
                let mut grids = [
                    vec![0u8; COLS * rows],
                    vec![0u8; COLS * rows],
                    vec![0u8; COLS * rows],
                ];
                for r in 0..rows {
                    for c in 0..COLS {
                        let (x0, y0) = ((c as f32 * cell) as usize, (r as f32 * cell) as usize);
                        let (x1, y1) = (
                            (((c + 1) as f32 * cell) as usize).min(s_w),
                            (((r + 1) as f32 * cell) as usize).min(s_h),
                        );
                        let (mut sums, mut n) = ([0u64; 3], 0u64);
                        for y in (y0..y1).step_by(SAMPLE_STEP) {
                            let fy = ((y as f32 * ky) as usize).min(f_h - 1);
                            for x in (x0..x1).step_by(SAMPLE_STEP) {
                                let fx = ((x as f32 * kx) as usize).min(f_w - 1);
                                let p = s[y * s_stride + x];
                                let (pb, pa) = (b[fy * b_stride + fx], a[fy * a_stride + fx]);
                                sums[0] += u64::from(p.abs_diff(pb));
                                sums[1] += u64::from(p.abs_diff(pa));
                                sums[2] += u64::from(pb.abs_diff(pa));
                                n += 1;
                            }
                        }
                        for (grid, sum) in grids.iter_mut().zip(sums) {
                            grid[r * COLS + c] = (sum / n.max(1)).min(255) as u8;
                        }
                    }
                }
                let [vs_before, vs_after, moved] = grids;
                still_diff(&vs_before, &vs_after, &moved)
            })
        })
    })
    .flatten()
    .flatten();
    let Some(diff) = diff else {
        return Vec::new();
    };
    if tracing::enabled!(tracing::Level::DEBUG) {
        let map: Vec<String> = diff
            .chunks(COLS)
            .map(|row| {
                row.iter()
                    .map(|&d| match d {
                        d if d >= agent_screen_model::hidden::STRONG => '#',
                        d if d >= agent_screen_model::hidden::WEAK => '+',
                        _ => '.',
                    })
                    .collect()
            })
            .collect();
        tracing::debug!(
            "ios_cd secure diff, screenshot vs stream:\n{}",
            map.join("\n")
        );
    }
    hidden_rects(&diff, COLS, rows)
        .into_iter()
        .map(|CellRect { c0, r0, c1, r1 }| {
            let (x, y) = (c0 as f32 * cell, r0 as f32 * cell);
            let w = (c1 as f32 * cell).min(sw as f32) - x;
            let h = (r1 as f32 * cell).min(sh as f32) - y;
            (x, y, w, h)
        })
        .collect()
}

/// A coarse luma grid of `frame` ([`COLS`] columns of square cells), to tell
/// whether the stream changed since the last screenshot.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel coordinates are non-negative and far below 2^24, where f32 is exact"
)]
pub(crate) fn luma_grid(frame: &CVPixelBuffer) -> Option<Vec<u8>> {
    with_luma(frame, |f, stride, w, h| {
        let cell = w as f32 / COLS as f32;
        let rows = (h as f32 / cell).floor() as usize;
        let mut grid = Vec::with_capacity(COLS * rows);
        for r in 0..rows {
            for c in 0..COLS {
                let (x0, y0) = ((c as f32 * cell) as usize, (r as f32 * cell) as usize);
                let (x1, y1) = (
                    (((c + 1) as f32 * cell) as usize).min(w),
                    (((r + 1) as f32 * cell) as usize).min(h),
                );
                let (mut sum, mut n) = (0u64, 0u64);
                for y in (y0..y1).step_by(SAMPLE_STEP) {
                    for x in (x0..x1).step_by(SAMPLE_STEP) {
                        sum += u64::from(f[y * stride + x]);
                        n += 1;
                    }
                }
                grid.push((sum / n.max(1)) as u8);
            }
        }
        grid
    })
}
