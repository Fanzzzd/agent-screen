//! The video socket: its 12-byte packet headers, the device name, and H.264
//! Annex B framing turned into AVCC for `VideoToolbox`.

/// `"h264"` in ASCII, the video stream's first 4 bytes after the device name.
#[cfg(not(test))]
use crate::prelude::*;
pub const CODEC_H264: u32 = 0x6832_3634;

/// The device name field that opens the first socket.
pub const DEVICE_NAME_LEN: usize = 64;

/// Every video packet and session packet starts with a 12-byte header.
pub const HEADER_LEN: usize = 12;

const FLAG_CONFIG: u64 = 1 << 62;
const FLAG_KEY_FRAME: u64 = 1 << 61;
const PTS_MASK: u64 = FLAG_KEY_FRAME - 1;

/// One parsed 12-byte header of the video stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Header {
    /// A new capture session (the first one, or after a rotation): the
    /// size of the frames that follow. Touches must name this size.
    Session {
        width: u32,
        height: u32,
        client_resized: bool,
    },
    /// A media packet of `len` bytes follows. `pts` is `None` for a config
    /// packet (SPS and PPS).
    Packet {
        pts: Option<u64>,
        config: bool,
        key_frame: bool,
        len: u32,
    },
}

/// Parse a 12-byte header as `sc_demuxer_recv_header` lays it out. The
/// most significant bit marks a session packet.
pub fn parse_header(h: &[u8; HEADER_LEN]) -> Header {
    if h[0] & 0x80 != 0 {
        return Header::Session {
            width: be32(&h[4..8]),
            height: be32(&h[8..12]),
            client_resized: h[3] & 1 != 0,
        };
    }
    let pts_flags = be64(&h[0..8]);
    let config = pts_flags & FLAG_CONFIG != 0;
    Header::Packet {
        pts: (!config).then_some(pts_flags & PTS_MASK),
        config,
        key_frame: pts_flags & FLAG_KEY_FRAME != 0,
        len: be32(&h[8..12]),
    }
}

/// The device name the server sends first: NUL-terminated within 64 bytes.
pub fn parse_device_name(field: &[u8]) -> String {
    let field = &field[..field.len().min(DEVICE_NAME_LEN)];
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

pub(crate) fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

pub(crate) fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// H.264 NAL unit types the client handles.
pub const NAL_IDR: u8 = 5;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

/// The NAL unit type of `nal` (its first byte's low 5 bits).
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1f)
}

/// Visit each non-empty NAL unit in an Annex B byte stream split at `00 00 01`
/// or `00 00 00 01` start codes without allocating an index vector. Bytes
/// before the first start code and empty units are dropped; trailing zero bytes
/// of each unit belong to the next start code.
fn for_each_annex_b_nal<'a>(data: &'a [u8], mut f: impl FnMut(&'a [u8])) {
    let mut i = 0;
    let mut body = loop {
        if i + 3 > data.len() {
            return;
        }
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            break i + 3;
        }
        i += 1;
    };
    i = body;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let mut end = i;
            while end > body && data[end - 1] == 0 {
                end -= 1;
            }
            if end > body {
                f(&data[body..end]);
            }
            body = i + 3;
            i = body;
        } else {
            i += 1;
        }
    }
    let mut end = data.len();
    while end > body && data[end - 1] == 0 {
        end -= 1;
    }
    if end > body {
        f(&data[body..end]);
    }
}

/// Accumulates H.264 SPS and PPS across Annex B packets (some hardware encoders
/// deliver SPS and PPS in separate config packets) and resets on a new
/// `Header::Session` so stale parameter sets from a prior orientation are never
/// mixed with new ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParameterSets {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl ParameterSets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear cached SPS and PPS at the start of a new capture session.
    pub fn reset(&mut self) {
        self.sps = None;
        self.pps = None;
    }

    /// Return the currently cached `(sps, pps)` pair, if both are known.
    pub fn pair(&self) -> Option<(&[u8], &[u8])> {
        Some((self.sps.as_deref()?, self.pps.as_deref()?))
    }
}

/// Decision for the next non-config H.264 packet while resynchronizing after a
/// decoder reset or `Header::Session`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResyncAction {
    /// Feed this packet to the decoder.
    Decode,
    /// Drop this buffered non-key frame while waiting for the fresh IDR frame.
    Skip,
    /// Too many non-key frames arrived without an IDR; surface a stream error.
    Exhausted,
}

/// Gate that skips buffered non-key frames after `kVTInvalidSessionErr`,
/// `reset_video()`, or a new `Header::Session` until a key frame arrives
/// (bounded by `MAX_SKIP` so a wedged encoder still triggers recovery).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyframeResync {
    awaiting: bool,
    skipped: u32,
}

impl KeyframeResync {
    /// ~2 seconds of buffered 60 FPS P-frames before declaring the encoder wedged.
    const MAX_SKIP: u32 = 120;

    /// Arm the gate so buffered P-frames are skipped until the next key frame.
    pub fn arm(&mut self) {
        self.awaiting = true;
        self.skipped = 0;
    }

    pub const fn is_awaiting(&self) -> bool {
        self.awaiting
    }

    pub const fn skipped(&self) -> u32 {
        self.skipped
    }

    /// Advance the gate with the next non-config media packet.
    pub fn on_packet(&mut self, key_frame: bool) -> ResyncAction {
        if !self.awaiting {
            return ResyncAction::Decode;
        }
        if key_frame {
            self.awaiting = false;
            self.skipped = 0;
            return ResyncAction::Decode;
        }
        self.skipped = self.skipped.saturating_add(1);
        if self.skipped > Self::MAX_SKIP {
            self.awaiting = false;
            return ResyncAction::Exhausted;
        }
        ResyncAction::Skip
    }
}

/// Single-pass Annex B frame parser: updates `param_sets` (SPS/PPS), checks
/// for H.264 IDR slices, and writes length-prefixed AVCC media NAL units into
/// `avcc_out` while reusing `avcc_out`'s buffer allocation. Parameter sets and
/// access unit delimiters stay out: the format description holds the former,
/// and `VideoToolbox` needs neither in a sample.
///
/// Returns `(param_changed, is_idr)` where `param_changed` is `true` when SPS
/// or PPS changed in `packet` and both SPS and PPS are now available.
#[expect(
    clippy::cast_possible_truncation,
    reason = "AVCC lengths are 4 bytes and a NAL unit is far below 4 GiB"
)]
pub fn parse_annex_b_frame_into(
    param_sets: &mut ParameterSets,
    packet: &[u8],
    avcc_out: &mut Vec<u8>,
) -> (bool, bool) {
    avcc_out.clear();
    let mut param_updated = false;
    let mut is_idr = false;
    for_each_annex_b_nal(packet, |nal| match nal_type(nal) {
        Some(NAL_SPS) => {
            if param_sets.sps.as_deref() != Some(nal) {
                param_sets.sps = Some(nal.to_vec());
                param_updated = true;
            }
        }
        Some(NAL_PPS) => {
            if param_sets.pps.as_deref() != Some(nal) {
                param_sets.pps = Some(nal.to_vec());
                param_updated = true;
            }
        }
        Some(NAL_AUD) => {}
        other => {
            if other == Some(NAL_IDR) {
                is_idr = true;
            }
            avcc_out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            avcc_out.extend_from_slice(nal);
        }
    });
    (param_updated && param_sets.pair().is_some(), is_idr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_header_has_the_msb_and_carries_the_size() {
        let mut h = [0u8; 12];
        h[0] = 0x80;
        h[3] = 1;
        h[4..8].copy_from_slice(&1080u32.to_be_bytes());
        h[8..12].copy_from_slice(&2400u32.to_be_bytes());
        assert_eq!(
            parse_header(&h),
            Header::Session {
                width: 1080,
                height: 2400,
                client_resized: true
            }
        );
    }

    #[test]
    fn config_is_bit_62_and_key_frame_bit_61() {
        let mut h = [0u8; 12];
        h[0..8].copy_from_slice(&(1u64 << 62).to_be_bytes());
        h[8..12].copy_from_slice(&27u32.to_be_bytes());
        assert_eq!(
            parse_header(&h),
            Header::Packet {
                pts: None,
                config: true,
                key_frame: false,
                len: 27
            }
        );
        h[0..8].copy_from_slice(&((1u64 << 61) | 0x0001_e240).to_be_bytes());
        h[8..12].copy_from_slice(&9000u32.to_be_bytes());
        assert_eq!(
            parse_header(&h),
            Header::Packet {
                pts: Some(123_456),
                config: false,
                key_frame: true,
                len: 9000
            }
        );
        // A plain frame: no flags, the PTS is all of the low bits.
        h[0..8].copy_from_slice(&((1u64 << 60) + 5).to_be_bytes());
        assert_eq!(
            parse_header(&h),
            Header::Packet {
                pts: Some((1u64 << 60) + 5),
                config: false,
                key_frame: false,
                len: 9000
            }
        );
    }

    #[test]
    fn device_name_stops_at_nul() {
        let mut field = [0u8; 64];
        field[..7].copy_from_slice(b"Pixel 9");
        assert_eq!(parse_device_name(&field), "Pixel 9");
        assert_eq!(parse_device_name(&[b'a'; 64]), "a".repeat(64));
    }

    const STREAM: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, // SPS
        0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, // PPS
        0, 0, 1, 0x65, 0x88, 0x84, 0x00, // IDR, 3-byte start code
        0, 0, 0, 1, 0x06, 0x05, 0x00, 0x00, // SEI with a trailing zero
    ];

    #[test]
    fn a_session_reset_never_pairs_old_and_new_parameter_sets() {
        let mut sets = ParameterSets::new();
        let mut avcc = Vec::new();
        parse_annex_b_frame_into(&mut sets, STREAM, &mut avcc);
        assert!(sets.pair().is_some());

        sets.reset();
        assert_eq!(sets.pair(), None);
        let pps2 = &[0, 0, 0, 1, 0x68, 0xee, 0x38, 0x80];
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, pps2, &mut avcc),
            (false, false)
        );
        assert_eq!(sets.pair(), None);
        let sps2 = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28];
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, sps2, &mut avcc),
            (true, false)
        );
        assert_eq!(
            sets.pair(),
            Some((&[0x67, 0x64, 0x00, 0x28][..], &[0x68, 0xee, 0x38, 0x80][..]))
        );
    }

    #[test]
    fn keyframe_resync_skips_buffered_p_frames_until_idr_or_cap() {
        let mut resync = KeyframeResync::default();
        assert_eq!(resync.on_packet(false), ResyncAction::Decode);

        // Arm after kVTInvalidSessionErr or reset_video(): skip buffered P-frames.
        resync.arm();
        assert!(resync.is_awaiting());
        assert_eq!(resync.on_packet(false), ResyncAction::Skip);
        assert_eq!(resync.on_packet(false), ResyncAction::Skip);
        assert_eq!(resync.skipped(), 2);

        // Fresh key frame clears the gate and decodes immediately.
        assert_eq!(resync.on_packet(true), ResyncAction::Decode);
        assert!(!resync.is_awaiting());
        assert_eq!(resync.on_packet(false), ResyncAction::Decode);

        // If no key frame ever arrives, bounded cap trips Exhausted.
        resync.arm();
        for _ in 0..120 {
            assert_eq!(resync.on_packet(false), ResyncAction::Skip);
        }
        assert_eq!(resync.on_packet(false), ResyncAction::Exhausted);
        assert!(!resync.is_awaiting());
    }

    #[test]
    fn single_pass_annex_b_into_updates_params_detects_idr_and_reuses_buffer() {
        let mut sets = ParameterSets::new();
        let mut avcc = Vec::with_capacity(128);
        let base_ptr = avcc.as_ptr();
        let base_cap = avcc.capacity();

        // Split SPS then PPS config packets: param_changed becomes true once both exist.
        let sps_only = &[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f];
        let pps_only = &[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, sps_only, &mut avcc),
            (false, false)
        );
        assert!(avcc.is_empty());
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, pps_only, &mut avcc),
            (true, false)
        );
        assert!(avcc.is_empty());
        assert_eq!(
            sets.pair(),
            Some((&[0x67, 0x42, 0x00, 0x1f][..], &[0x68, 0xce, 0x3c, 0x80][..]))
        );

        // STREAM carries identical SPS+PPS plus IDR and SEI: no param change, is_idr = true.
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, STREAM, &mut avcc),
            (false, true)
        );
        assert_eq!(
            avcc,
            vec![0, 0, 0, 3, 0x65, 0x88, 0x84, 0, 0, 0, 2, 0x06, 0x05]
        );
        assert_eq!(avcc.as_ptr(), base_ptr);
        assert_eq!(avcc.capacity(), base_cap);

        // Plain P-frame with AUD: clears previous AVCC output in place with zero reallocation.
        let p_frame = &[0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x41, 0x9a];
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, p_frame, &mut avcc),
            (false, false)
        );
        assert_eq!(avcc, vec![0, 0, 0, 2, 0x41, 0x9a]);
        assert_eq!(avcc.as_ptr(), base_ptr);
        assert_eq!(avcc.capacity(), base_cap);

        // Bytes without a start code carry no unit.
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, &[0x12, 0x34], &mut avcc),
            (false, false)
        );
        assert!(avcc.is_empty());

        // Changed SPS triggers param_changed = true.
        let new_sps_and_idr = &[
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0, 0, 1, 0x65, 0x88, 0x84,
        ];
        assert_eq!(
            parse_annex_b_frame_into(&mut sets, new_sps_and_idr, &mut avcc),
            (true, true)
        );
        assert_eq!(avcc, vec![0, 0, 0, 3, 0x65, 0x88, 0x84]);
        assert_eq!(avcc.as_ptr(), base_ptr);
    }
}
