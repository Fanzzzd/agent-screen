//! Android's uncompressed `adb exec-out screencap` output, decoded straight to
//! `420f` with vImage scaling.

use super::compute_target_dims;
use super::pixel::{RGBA_PERMUTE_TO_ARGB, rgba_to_nv12_pixel_buffer, scale_to_420f_pixel_buffer};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;

/// Parse Android's uncompressed `adb exec-out screencap` output directly into an
/// IOSurface-backed 420f `CVPixelBuffer`, bypassing slow on-device PNG compression
/// and host-side PNG decoding (3–5x faster for live preview).
///
/// Android screencap binary header:
/// - Android <= 8: 12 bytes `[width: u32 LE, height: u32 LE, format: u32 LE]`
/// - Android >= 9: 16 bytes `[width: u32 LE, height: u32 LE, format: u32 LE, colorspace: u32 LE]`
///
/// Only `format == 1` (`PIXEL_FORMAT_RGBA_8888`) is decoded here.
pub(crate) fn decode_android_raw_screencap(
    bytes: &[u8],
    max_dim: Option<usize>,
) -> Result<(CFRetained<CVPixelBuffer>, u32, u32), String> {
    let header = parse_android_raw_header(bytes)?;
    let (w, h) = (header.width, header.height);
    let (dst_w, dst_h) = compute_target_dims(w, h, max_dim);
    let pb = if dst_w == w && dst_h == h {
        rgba_to_nv12_pixel_buffer(header.pixels, dst_w, dst_h)?
    } else {
        scale_to_420f_pixel_buffer(header.pixels, (w, h), (dst_w, dst_h), &RGBA_PERMUTE_TO_ARGB)?
    };
    Ok((pb, header.width_px, header.height_px))
}

struct RawScreencap<'a> {
    width: usize,
    height: usize,
    width_px: u32,
    height_px: u32,
    pixels: &'a [u8],
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn parse_android_raw_header(bytes: &[u8]) -> Result<RawScreencap<'_>, String> {
    if bytes.len() < 16 {
        return Err("android raw screencap too short".into());
    }
    let (width_px, height_px, format) = (le_u32(bytes, 0), le_u32(bytes, 4), le_u32(bytes, 8));
    if format != 1 || width_px == 0 || height_px == 0 || width_px > 8192 || height_px > 8192 {
        return Err(format!(
            "unsupported android raw screencap header ({width_px}x{height_px}, fmt={format})"
        ));
    }
    let width = usize::try_from(width_px).map_err(|e| e.to_string())?;
    let height = usize::try_from(height_px).map_err(|e| e.to_string())?;
    let payload_len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or("android raw screencap dimensions overflow")?;
    for header_len in [16usize, 12usize] {
        if bytes.len() >= header_len + payload_len && bytes.len() <= header_len + payload_len + 64 {
            return Ok(RawScreencap {
                width,
                height,
                width_px,
                height_px,
                pixels: &bytes[header_len..header_len + payload_len],
            });
        }
    }
    Err(format!(
        "android raw screencap size mismatch: got {}, expected {} + 12/16",
        bytes.len(),
        payload_len
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_header(fields: &[u32]) -> Vec<u8> {
        fields.iter().flat_map(|f| f.to_le_bytes()).collect()
    }

    #[test]
    fn parses_android_raw_screencap_12_and_16_byte_headers() {
        let pixels = vec![128u8; 4 * 4 * 4];
        let mut raw16 = raw_header(&[4, 4, 1, 0]);
        raw16.extend_from_slice(&pixels);
        let parsed = parse_android_raw_header(&raw16).unwrap();
        assert_eq!(
            (parsed.width, parsed.height, parsed.pixels.len()),
            (4, 4, 64)
        );

        let mut raw12 = raw_header(&[4, 4, 1]);
        raw12.extend_from_slice(&pixels);
        let parsed = parse_android_raw_header(&raw12).unwrap();
        assert_eq!(
            (parsed.width, parsed.height, parsed.pixels.len()),
            (4, 4, 64)
        );

        // Non-RGBA format (e.g. RGB_565 = 4) is rejected so caller falls back to PNG.
        let mut bad = raw16.clone();
        bad[8..12].copy_from_slice(&4u32.to_le_bytes());
        assert!(parse_android_raw_header(&bad).is_err());
    }
}
