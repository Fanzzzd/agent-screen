//! Hardware JPEG decode: orientation-1 baseline JPEGs go through a
//! VideoToolbox `VTDecompressionSession` (`kCMVideoCodecType_JPEG`) straight
//! to pooled `IOSurface` `420f`.

use super::{WARN, compute_target_dims};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn ASJpegDecoderCreate(
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        status_out: *mut i32,
    ) -> *mut c_void;
    fn ASJpegDecoderDestroy(raw: *mut c_void);
    fn ASJpegDecoderDecode(
        raw: *mut c_void,
        data: *const u8,
        len: usize,
        status_out: *mut i32,
    ) -> *mut CVPixelBuffer;
}

struct CachedJpegDecoder {
    key: (u32, u32, u32, u32),
    raw: *mut c_void,
}

impl Drop for CachedJpegDecoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: the cache owns this decoder and destroys it exactly once.
            unsafe { ASJpegDecoderDestroy(self.raw) };
        }
    }
}

thread_local! {
    static JPEG_DECODER: RefCell<Option<CachedJpegDecoder>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JpegHeader {
    width: u32,
    height: u32,
    orientation: u16,
    progressive: bool,
}

/// Decode `bytes` on the hardware path when it is a baseline orientation-1
/// JPEG. `None` means the caller should fall back to ImageIO.
pub(super) fn try_decode(
    bytes: &[u8],
    max_dim: Option<usize>,
) -> Option<(CFRetained<CVPixelBuffer>, u32, u32)> {
    let Some(hdr) = parse_jpeg_header(bytes) else {
        WARN.warn_steady("jpeg-header", || {
            format!(
                "frame: JPEG header parse failed (len={}); falling back to ImageIO software decode",
                bytes.len()
            )
        });
        return None;
    };
    if hdr.orientation != 1 || hdr.progressive || hdr.width < 2 || hdr.height < 2 {
        return None;
    }
    let (src_w, src_h) = (
        usize::try_from(hdr.width).ok()?,
        usize::try_from(hdr.height).ok()?,
    );
    let (dst_w, dst_h) = compute_target_dims(src_w, src_h, max_dim);
    let (dst_w, dst_h) = (u32::try_from(dst_w).ok()?, u32::try_from(dst_h).ok()?);
    match decode_jpeg_hardware(bytes, hdr.width, hdr.height, dst_w, dst_h) {
        Ok(pb) => Some((pb, hdr.width, hdr.height)),
        Err(reason) => {
            WARN.warn_steady("vt-jpeg", || {
                format!("frame: {reason}; falling back to ImageIO software decode")
            });
            None
        }
    }
}

/// Parse JPEG SOF0/SOF2 dimensions and EXIF orientation (tag `0x0112`) in pure Rust.
fn parse_jpeg_header(bytes: &[u8]) -> Option<JpegHeader> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    let mut orientation = 1u16;
    while i + 1 < bytes.len() {
        // Skip fill 0xFF bytes before marker.
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        // EOI or SOS before finding SOF.
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        // Standalone markers with no payload length.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        let seg_len = usize::from(u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]));
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        let payload = &bytes[i + 2..i + seg_len];
        match marker {
            0xE1 => {
                if let Some(o) = parse_exif_orientation(payload) {
                    orientation = o;
                }
            }
            0xC0 | 0xC2 => return parse_sof(payload, orientation, marker == 0xC2),
            _ => {}
        }
        i += seg_len;
    }
    None
}

/// Read the frame size from a SOF0/SOF2 segment payload.
fn parse_sof(payload: &[u8], orientation: u16, progressive: bool) -> Option<JpegHeader> {
    if payload.len() < 5 {
        return None;
    }
    let height = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
    let width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
    (width > 0 && height > 0).then_some(JpegHeader {
        width,
        height,
        orientation,
        progressive,
    })
}

/// Extract EXIF IFD0 Orientation (`0x0112`) from an APP1 payload (`Exif\0\0...`).
fn parse_exif_orientation(app1: &[u8]) -> Option<u16> {
    if app1.len() < 14 || &app1[..6] != b"Exif\0\0" {
        return None;
    }
    let tiff = &app1[6..];
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(s)
        } else {
            u16::from_be_bytes(s)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0 = usize::try_from(read_u32(4)?).ok()?;
    let count = usize::from(read_u16(ifd0)?);
    let entries_start = ifd0 + 2;
    for idx in 0..count {
        let entry = entries_start.checked_add(idx.checked_mul(12)?)?;
        if entry + 12 > tiff.len() {
            break;
        }
        // SHORT (type 3), count 1, value stored in first 2 bytes of value/offset field.
        if read_u16(entry)? == 0x0112 && read_u16(entry + 2)? == 3 && read_u32(entry + 4)? >= 1 {
            return read_u16(entry + 8);
        }
    }
    None
}

/// Fast hardware JPEG -> `IOSurface` `420f` decode via `VideoToolbox`.
fn decode_jpeg_hardware(
    bytes: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<CFRetained<CVPixelBuffer>, String> {
    let key = (src_w, src_h, dst_w, dst_h);
    JPEG_DECODER.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_none_or(|cached| cached.key != key) {
            *guard = None;
            let mut create_status = 0i32;
            // SAFETY: plain integer arguments and a valid out pointer for the status.
            let raw = unsafe {
                ASJpegDecoderCreate(src_w, src_h, dst_w, dst_h, &raw mut create_status)
            };
            if raw.is_null() {
                return Err(format!(
                    "VideoToolbox JPEG session init failed for {src_w}x{src_h}->{dst_w}x{dst_h} (OSStatus={create_status})"
                ));
            }
            *guard = Some(CachedJpegDecoder { key, raw });
        }
        let raw = guard
            .as_ref()
            .ok_or_else(|| "VideoToolbox JPEG decoder missing from thread cache".to_string())?
            .raw;
        let mut status = 0i32;
        // SAFETY: `raw` is this thread's live decoder and `bytes` outlives the call.
        let pb_ref =
            unsafe { ASJpegDecoderDecode(raw, bytes.as_ptr(), bytes.len(), &raw mut status) };
        let Some(ptr) = NonNull::new(pb_ref) else {
            // Reset broken session so the next frame retries cleanly or falls back.
            if status != 0 {
                *guard = None;
            }
            return Err(format!(
                "VideoToolbox JPEG decode failed for {src_w}x{src_h}->{dst_w}x{dst_h} (OSStatus={status}, bytes={})",
                bytes.len()
            ));
        };
        // SAFETY: the decoder returns a +1 reference that `CFRetained` now owns.
        Ok(unsafe { CFRetained::from_raw(ptr) })
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::encode_test_jpeg;
    use super::*;
    use objc2_core_video::{
        CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    };

    #[test]
    fn parses_jpeg_sof0_dimensions_and_exif_orientation() {
        // Minimal JPEG with APP1 EXIF Orientation=6 (little-endian II) + SOF0 1179x2556.
        let mut jpg = vec![0xFF, 0xD8];
        // APP1 payload: "Exif\0\0" + TIFF header "II" + 42 + IFD0 offset 8 + 1 entry (0x0112 = 6).
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend_from_slice(b"II");
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD entry
        exif.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
        exif.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        exif.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        exif.extend_from_slice(&6u16.to_le_bytes()); // value = 6
        exif.extend_from_slice(&0u16.to_le_bytes()); // padding
        jpg.extend_from_slice(&[0xFF, 0xE1]);
        let app1_len = u16::try_from(exif.len() + 2).unwrap();
        jpg.extend_from_slice(&app1_len.to_be_bytes());
        jpg.extend_from_slice(&exif);

        // SOF0 segment: precision=8, height=2556, width=1179, components=3.
        jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        jpg.extend_from_slice(&2556u16.to_be_bytes());
        jpg.extend_from_slice(&1179u16.to_be_bytes());
        jpg.extend_from_slice(&[0x03, 0x01, 0x11, 0x00]);
        jpg.extend_from_slice(&[0xFF, 0xD9]);

        let parsed = parse_jpeg_header(&jpg).expect("should parse JPEG SOF0 + EXIF");
        assert_eq!(parsed.width, 1179);
        assert_eq!(parsed.height, 2556);
        assert_eq!(parsed.orientation, 6);
        assert!(!parsed.progressive);
        assert_eq!(parse_jpeg_header(b"not a jpeg"), None);
    }

    #[test]
    fn videotoolbox_decodes_jpeg_directly_to_420f_and_downscales() {
        let jpg = encode_test_jpeg(320, 640);
        let hdr = parse_jpeg_header(&jpg).expect("encoded JPEG should parse");
        assert_eq!((hdr.width, hdr.height, hdr.orientation), (320, 640, 1));

        let pb_hw = decode_jpeg_hardware(&jpg, 320, 640, 160, 320)
            .expect("VideoToolbox JPEG decoder should emit 420f buffer");
        assert_eq!(
            CVPixelBufferGetPixelFormatType(&pb_hw),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        assert_eq!(
            (
                CVPixelBufferGetWidth(&pb_hw),
                CVPixelBufferGetHeight(&pb_hw)
            ),
            (160, 320)
        );
    }

    #[test]
    fn hardware_jpeg_decode_reports_osstatus_on_invalid_input() {
        let err = decode_jpeg_hardware(b"\xFF\xD8\x00\x00", 320, 640, 160, 320)
            .expect_err("truncated JPEG must fail hardware decode with OSStatus");
        assert!(err.contains("OSStatus="), "unexpected error: {err}");

        let init_err = decode_jpeg_hardware(b"\xFF\xD8\xFF\xD9", 0, 0, 0, 0)
            .expect_err("zero dimensions must fail decoder init with OSStatus");
        assert!(
            init_err.contains("OSStatus="),
            "unexpected init error: {init_err}"
        );
    }
}
