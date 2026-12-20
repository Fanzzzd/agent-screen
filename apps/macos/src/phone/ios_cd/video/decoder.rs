//! VideoToolbox HEVC decoding: Annex-B access units in,
//! `420f` `IOSurface`-backed `CVPixelBuffer`s out, plus the centre-strip
//! hash the `debugIosCd` gate uses to see the picture change.

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidth,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::Instant;

unsafe extern "C" {
    fn ASVideoDecoderCreate() -> *mut c_void;
    fn ASVideoDecoderDestroy(raw: *mut c_void);
    fn ASVideoDecoderConfigureHEVC(
        raw: *mut c_void,
        vps: *const u8,
        vps_len: usize,
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
    ) -> i32;
    fn ASVideoDecoderDecodeAvcc(
        raw: *mut c_void,
        data: *const u8,
        len: usize,
        status_out: *mut i32,
    ) -> *mut CVPixelBuffer;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(pixel_buffer: *const CVPixelBuffer) -> *const c_void;
}

/// Result of decoding one assembled HEVC access unit through VideoToolbox.
pub(crate) struct DecodeOutcome {
    pub at: Instant,
    pub buffer: Option<CFRetained<CVPixelBuffer>>,
    pub status: i32,
}

/// Stateful HEVC Annex-B -> HVCC VideoToolbox decoder emitting `420f` `IOSurface` frames.
pub(crate) struct CdVideoDecoder {
    raw: NonNull<c_void>,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    seen_irap: bool,
    au_nals: Vec<Vec<u8>>,
    au_has_irap: bool,
}

// SAFETY: ASVideoDecoder has no thread affinity and is used exclusively by one decode task.
unsafe impl Send for CdVideoDecoder {}

impl CdVideoDecoder {
    pub(crate) fn new() -> Result<Self, String> {
        // SAFETY: the constructor takes no arguments; null is handled below.
        let raw = NonNull::new(unsafe { ASVideoDecoderCreate() })
            .ok_or_else(|| "ASVideoDecoderCreate returned null".to_string())?;
        Ok(Self {
            raw,
            vps: None,
            sps: None,
            pps: None,
            seen_irap: false,
            au_nals: Vec::new(),
            au_has_irap: false,
        })
    }

    pub(super) fn needs_keyframe(&self) -> bool {
        !self.seen_irap
    }

    /// iOS accepts HID events only with an active display stream. Without
    /// a viewer, keep the parameter sets but discard slices until the next
    /// random access point. Agent screenshots use a separate service.
    pub(super) fn feed_annexb(
        &mut self,
        bytes: &[u8],
        flush_end: bool,
        watching: bool,
    ) -> Vec<DecodeOutcome> {
        if !watching {
            self.seen_irap = false;
            self.au_nals.clear();
            self.au_has_irap = false;
        }
        let mut out = Vec::new();
        for nal in split_annexb(bytes) {
            if nal.len() < 2 {
                continue;
            }
            let ntype = (nal[0] >> 1) & 0x3f;
            match ntype {
                35 => {
                    // AUD marks the boundary before the next access unit.
                    if let Some(frame) = self.flush_au() {
                        out.push(frame);
                    }
                }
                32..=34 => {
                    let set = match ntype {
                        32 => &mut self.vps,
                        33 => &mut self.sps,
                        _ => &mut self.pps,
                    };
                    if set.as_deref() != Some(nal) {
                        *set = Some(nal.to_vec());
                        self.seen_irap = false;
                    }
                }
                0..=31 if watching => {
                    if (16..=23).contains(&ntype) {
                        self.au_has_irap = true;
                    }
                    self.au_nals.push(nal.to_vec());
                }
                _ => {}
            }
        }
        if flush_end && let Some(frame) = self.flush_au() {
            out.push(frame);
        }
        out
    }

    fn try_configure(&mut self) -> bool {
        let (Some(v), Some(s), Some(p)) = (&self.vps, &self.sps, &self.pps) else {
            return false;
        };
        // SAFETY: `raw` is a live decoder and each pointer/length pair
        // comes from a `Vec` that outlives the call.
        let status = unsafe {
            ASVideoDecoderConfigureHEVC(
                self.raw.as_ptr(),
                v.as_ptr(),
                v.len(),
                s.as_ptr(),
                s.len(),
                p.as_ptr(),
                p.len(),
            )
        };
        if status != 0 {
            tracing::warn!(
                "ios_cd: ASVideoDecoderConfigureHEVC failed: OSStatus={status} (vps={}, sps={}, pps={})",
                v.len(),
                s.len(),
                p.len()
            );
        }
        status == 0
    }

    fn flush_au(&mut self) -> Option<DecodeOutcome> {
        if self.au_nals.is_empty() {
            return None;
        }
        let nals = std::mem::take(&mut self.au_nals);
        let is_irap = std::mem::take(&mut self.au_has_irap);
        if !self.seen_irap && (!is_irap || !self.try_configure()) {
            return None;
        }

        let total_len: usize = nals.iter().map(|n| 4 + n.len()).sum();
        let mut hvcc = Vec::with_capacity(total_len);
        for nal in &nals {
            let len = u32::try_from(nal.len()).unwrap_or(u32::MAX);
            hvcc.extend_from_slice(&len.to_be_bytes());
            hvcc.extend_from_slice(nal);
        }

        let mut status = 0i32;
        // SAFETY: `raw` is a live decoder, `hvcc` outlives the call and
        // `status` is a valid out-pointer.
        let raw_pb = unsafe {
            ASVideoDecoderDecodeAvcc(
                self.raw.as_ptr(),
                hvcc.as_ptr(),
                hvcc.len(),
                &raw mut status,
            )
        };
        // SAFETY: a non-null result is a +1 retained `CVPixelBuffer` that `CFRetained` now owns.
        let buffer = NonNull::new(raw_pb).map(|ptr| unsafe { CFRetained::from_raw(ptr) });

        self.seen_irap = status == 0;

        Some(DecodeOutcome {
            at: Instant::now(),
            buffer,
            status,
        })
    }
}

impl Drop for CdVideoDecoder {
    fn drop(&mut self) {
        // SAFETY: `raw` came from `ASVideoDecoderCreate` and is destroyed once.
        unsafe { ASVideoDecoderDestroy(self.raw.as_ptr()) };
    }
}

/// Split an Annex-B byte stream on 3-byte (`00 00 01`) or 4-byte (`00 00 00 01`) start codes.
fn split_annexb(buf: &[u8]) -> Vec<&[u8]> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 2 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if i + 3 < buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                spans.push((i, i + 4));
                i += 4;
                continue;
            }
            if buf[i + 2] == 1 {
                spans.push((i, i + 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(spans.len());
    for (idx, &(_, payload_start)) in spans.iter().enumerate() {
        let end = spans.get(idx + 1).map_or(buf.len(), |&(s, _)| s);
        if payload_start < end {
            out.push(&buf[payload_start..end]);
        }
    }
    out
}

/// Compute FNV-1a center-strip luma hash and luma sum over plane 0 of a `420f` `CVPixelBuffer`
/// for live input-to-frame latency checks.
pub(crate) fn center_strip_hash_and_luma(pb: &CVPixelBuffer) -> (u64, u64, u32, u32, bool) {
    let w = u32::try_from(CVPixelBufferGetWidth(pb)).unwrap_or(u32::MAX);
    let h = u32::try_from(CVPixelBufferGetHeight(pb)).unwrap_or(u32::MAX);
    // SAFETY: `pb` is a live pixel buffer for the call.
    let has_iosurface = unsafe { !CVPixelBufferGetIOSurface(std::ptr::from_ref(pb)).is_null() };

    let mut hash: u64 = 1_469_598_103_934_665_603;
    let mut luma_sum: u64 = 0;

    // SAFETY: `pb` is valid; unlocked below before returning.
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) } == 0 {
        let y_base = CVPixelBufferGetBaseAddressOfPlane(pb, 0)
            .cast::<u8>()
            .cast_const();
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
        let y_w = CVPixelBufferGetWidthOfPlane(pb, 0);
        let y_h = CVPixelBufferGetHeightOfPlane(pb, 0);
        if !y_base.is_null() && y_w > 0 && y_h > 0 && y_stride >= y_w {
            let r0 = (y_h * 35) / 100;
            let r1 = (y_h * 65) / 100;
            let c0 = (y_w * 15) / 100;
            let c1 = (y_w * 85) / 100;
            for r in (r0..r1).step_by(4) {
                // SAFETY: `r < y_h` and `y_w <= y_stride`, so the row lies
                // inside the locked plane.
                let row = unsafe { std::slice::from_raw_parts(y_base.add(r * y_stride), y_w) };
                for &v in row[c0..c1].iter().step_by(4) {
                    luma_sum = luma_sum.saturating_add(u64::from(v));
                    let q = v >> 3;
                    hash ^= u64::from(q);
                    hash = hash.wrapping_mul(1_099_511_628_211);
                }
            }
        }
        // SAFETY: matches the successful lock call above.
        let unlock_status =
            unsafe { CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) };
        if unlock_status != 0 {
            tracing::debug!("ios_cd: CVPixelBuffer unlock returned {unlock_status}");
        }
    }

    (hash, luma_sum, w, h, has_iosurface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshots_discard_partial_video_but_keep_the_parameter_sets() {
        let mut decoder = CdVideoDecoder::new().unwrap();
        let key = [0, 0, 1, 38, 1, 2];
        let headers = [0, 0, 1, 64, 1, 3];
        decoder.feed_annexb(&key, false, true);
        assert!(decoder.au_has_irap);
        decoder.feed_annexb(&headers, false, false);
        decoder.feed_annexb(&key, false, false);
        assert!(decoder.au_nals.is_empty());
        assert!(!decoder.au_has_irap);
        assert_eq!(decoder.vps.as_deref(), Some(&headers[3..]));
        let delta = [0, 0, 1, 2, 1, 4];
        assert!(decoder.feed_annexb(&delta, true, true).is_empty());
        assert!(decoder.needs_keyframe());
    }
}
