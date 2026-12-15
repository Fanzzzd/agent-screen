//! The scrcpy v5.0.1 wire protocol, as the official client speaks it
//! (`app/src/server.c`, `demuxer.c`, `control_msg.c`): the video stream's
//! headers, H.264 Annex B to AVCC framing for VideoToolbox, and the control
//! messages that inject touches, keys, scrolls and text.

#[cfg(not(test))]
use crate::prelude::*;
/// The server version the client names on its command line. The server
/// refuses to start for any other.
pub const SERVER_VERSION: &str = "5.0.1";

/// `"h264"` in ASCII, the video stream's first 4 bytes after the device name.
pub const CODEC_H264: u32 = 0x6832_3634;

/// The device name field that opens the first socket.
pub const DEVICE_NAME_LEN: usize = 64;

/// Every video packet and session packet starts with a 12-byte header.
pub const HEADER_LEN: usize = 12;

const FLAG_CONFIG: u64 = 1 << 62;
const FLAG_KEY_FRAME: u64 = 1 << 61;
const PTS_MASK: u64 = FLAG_KEY_FRAME - 1;

/// The longest text one `INJECT_TEXT` message carries, in UTF-8 bytes.
pub const INJECT_TEXT_MAX_LEN: usize = 300;

/// Pointer ids the client reserves (`control_msg.h`).
pub const POINTER_ID_MOUSE: u64 = u64::MAX;
pub const POINTER_ID_GENERIC_FINGER: u64 = u64::MAX - 1;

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
    let pts_flags = u64::from_be_bytes(h[0..8].try_into().unwrap_or([0; 8]));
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

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

// MARK: H.264 framing

/// H.264 NAL unit types the client handles.
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

/// The NAL unit type of `nal` (its first byte's low 5 bits).
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1f)
}

/// Split an Annex B byte stream at its `00 00 01` / `00 00 00 01` start
/// codes. Bytes before the first start code and empty units are dropped;
/// trailing zero bytes of each unit belong to the next start code.
pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (n, &(_, body)) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(data.len(), |&(code, _)| code);
        while end > body && data[end - 1] == 0 {
            end -= 1;
        }
        if end > body {
            units.push(&data[body..end]);
        }
    }
    units
}

/// The last SPS and PPS in an Annex B packet, if it carries both.
pub fn parameter_sets(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut sps = None;
    let mut pps = None;
    for nal in split_annex_b(data) {
        match nal_type(nal) {
            Some(NAL_SPS) => sps = Some(nal),
            Some(NAL_PPS) => pps = Some(nal),
            _ => {}
        }
    }
    Some((sps?, pps?))
}

/// Re-frame an Annex B packet as AVCC (each unit prefixed with its 4-byte
/// big-endian length), the form a `CMSampleBuffer` carries. Parameter sets
/// and access unit delimiters stay out: the format description holds the
/// former, and VideoToolbox needs neither in a sample.
pub fn annex_b_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in split_annex_b(data) {
        if matches!(nal_type(nal), Some(NAL_SPS | NAL_PPS | NAL_AUD)) {
            continue;
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

// MARK: Control messages

const MSG_INJECT_KEYCODE: u8 = 0;
const MSG_INJECT_TEXT: u8 = 1;
const MSG_INJECT_TOUCH_EVENT: u8 = 2;
const MSG_INJECT_SCROLL_EVENT: u8 = 3;
const MSG_BACK_OR_SCREEN_ON: u8 = 4;
const MSG_RESET_VIDEO: u8 = 17;

/// `AMOTION_EVENT_ACTION_*` values a touch carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TouchAction {
    Down = 0,
    Up = 1,
    Move = 2,
}

/// `AKEY_EVENT_ACTION_*` values a key carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyAction {
    Down = 0,
    Up = 1,
}

/// A point in the video frame's pixels, with the frame size the client
/// believes in. The server drops events whose size is not the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
}

fn write_position(buf: &mut Vec<u8>, p: Position) {
    buf.extend_from_slice(&p.x.to_be_bytes());
    buf.extend_from_slice(&p.y.to_be_bytes());
    buf.extend_from_slice(&p.width.to_be_bytes());
    buf.extend_from_slice(&p.height.to_be_bytes());
}

/// `sc_float_to_u16fp`: `[0, 1]` to 16-bit fixed point, 1.0 saturating.
pub fn float_to_u16fp(f: f32) -> u16 {
    let u = (f.clamp(0.0, 1.0) * 65536.0) as u32;
    u.min(0xffff) as u16
}

/// `sc_float_to_i16fp`: `[-1, 1]` to signed 16-bit fixed point.
pub fn float_to_i16fp(f: f32) -> i16 {
    let i = (f.clamp(-1.0, 1.0) * 32768.0) as i32;
    i.min(0x7fff) as i16
}

/// `INJECT_KEYCODE`: 14 bytes.
pub fn inject_keycode(action: KeyAction, keycode: u32, repeat: u32, metastate: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(14);
    buf.push(MSG_INJECT_KEYCODE);
    buf.push(action as u8);
    buf.extend_from_slice(&keycode.to_be_bytes());
    buf.extend_from_slice(&repeat.to_be_bytes());
    buf.extend_from_slice(&metastate.to_be_bytes());
    buf
}

/// `INJECT_TEXT`: a 4-byte length and up to [`INJECT_TEXT_MAX_LEN`] bytes
/// of UTF-8, cut on a character boundary as the client does.
pub fn inject_text(text: &str) -> Vec<u8> {
    let text = &text[..utf8_truncation_index(text, INJECT_TEXT_MAX_LEN)];
    let mut buf = Vec::with_capacity(5 + text.len());
    buf.push(MSG_INJECT_TEXT);
    buf.extend_from_slice(&(text.len() as u32).to_be_bytes());
    buf.extend_from_slice(text.as_bytes());
    buf
}

/// `INJECT_TOUCH_EVENT`: 32 bytes.
pub fn inject_touch(
    action: TouchAction,
    pointer_id: u64,
    position: Position,
    pressure: f32,
    action_button: u32,
    buttons: u32,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(32);
    buf.push(MSG_INJECT_TOUCH_EVENT);
    buf.push(action as u8);
    buf.extend_from_slice(&pointer_id.to_be_bytes());
    write_position(&mut buf, position);
    buf.extend_from_slice(&float_to_u16fp(pressure).to_be_bytes());
    buf.extend_from_slice(&action_button.to_be_bytes());
    buf.extend_from_slice(&buttons.to_be_bytes());
    buf
}

/// `INJECT_SCROLL_EVENT`: 21 bytes. `hscroll` and `vscroll` are in wheel
/// notches, clamped to `[-16, 16]` as the client does.
pub fn inject_scroll(position: Position, hscroll: f32, vscroll: f32, buttons: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(21);
    buf.push(MSG_INJECT_SCROLL_EVENT);
    write_position(&mut buf, position);
    let h = float_to_i16fp((hscroll / 16.0).clamp(-1.0, 1.0));
    let v = float_to_i16fp((vscroll / 16.0).clamp(-1.0, 1.0));
    buf.extend_from_slice(&h.to_be_bytes());
    buf.extend_from_slice(&v.to_be_bytes());
    buf.extend_from_slice(&buttons.to_be_bytes());
    buf
}

/// `BACK_OR_SCREEN_ON`: 2 bytes.
pub fn back_or_screen_on(action: KeyAction) -> Vec<u8> {
    vec![MSG_BACK_OR_SCREEN_ON, action as u8]
}

/// `RESET_VIDEO`: 1 byte. The server restarts its encoder, which opens with
/// a fresh config packet and key frame.
pub fn reset_video() -> Vec<u8> {
    vec![MSG_RESET_VIDEO]
}

/// `sc_str_utf8_truncation_index`: the largest byte index `<= max_len`
/// that falls on a character boundary of `s`.
pub fn utf8_truncation_index(s: &str, max_len: usize) -> usize {
    if s.len() <= max_len {
        return s.len();
    }
    let mut i = max_len;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `text` cut into pieces that each fit one `INJECT_TEXT` message.
pub fn text_chunks(text: &str) -> Vec<&str> {
    let mut rest = text;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let cut = utf8_truncation_index(rest, INJECT_TEXT_MAX_LEN).max(1);
        let cut = (cut..=rest.len())
            .find(|&i| rest.is_char_boundary(i))
            .unwrap_or(rest.len());
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out
}

/// Whether the server can type `text` with `INJECT_TEXT`. It turns each
/// character into key events through the virtual keyboard's character map,
/// which only knows ASCII; other characters would be dropped one by one.
pub fn injectable_text(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_graphic() || c == ' ' || c == '\n' || c == '\t')
}

/// Map a point in the phone's screen pixels (`source`, which may name the
/// natural portrait size while the phone shows landscape) to the video
/// frame's pixels (`video`). The source size is turned to the video's
/// orientation first, so a rotated phone still maps edge to edge.
pub fn to_video_position(point: (f64, f64), source: (u32, u32), video: (u32, u32)) -> Position {
    let (vw, vh) = (video.0.max(1), video.1.max(1));
    let (mut sw, mut sh) = (source.0.max(1), source.1.max(1));
    if (sw > sh) != (vw > vh) && sw != sh && vw != vh {
        core::mem::swap(&mut sw, &mut sh);
    }
    let x = (point.0 * vw as f64 / sw as f64).round();
    let y = (point.1 * vh as f64 / sh as f64).round();
    Position {
        x: (x as i64).clamp(0, vw as i64 - 1) as i32,
        y: (y as i64).clamp(0, vh as i64 - 1) as i32,
        width: vw.min(u16::MAX as u32) as u16,
        height: vh.min(u16::MAX as u32) as u16,
    }
}

/// The points a swipe from `from` to `to` over `duration_ms` passes, one
/// every `step_ms`, ending on `to`; the first point is the touch-down.
pub fn swipe_points(
    from: (f64, f64),
    to: (f64, f64),
    duration_ms: u64,
    step_ms: u64,
) -> Vec<(f64, f64)> {
    let steps = (duration_ms / step_ms.max(1)).max(1);
    (0..=steps)
        .map(|i| {
            let t = i as f64 / steps as f64;
            (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
        })
        .collect()
}

/// The server's command line after `app_process / com.genymobile.scrcpy.Server`.
/// Video only, H.264 capped at `max_size` and 60 FPS, control on, the
/// clipboard left alone, through an `adb forward` tunnel.
pub fn server_args(scid: u32, max_size: u32, bit_rate: u32) -> Vec<String> {
    vec![
        SERVER_VERSION.to_string(),
        format!("scid={scid:08x}"),
        "log_level=warn".into(),
        format!("video_bit_rate={bit_rate}"),
        "audio=false".into(),
        "video_codec=h264".into(),
        format!("max_size={max_size}"),
        "max_fps=60".into(),
        "tunnel_forward=true".into(),
        "clipboard_autosync=false".into(),
    ]
}

/// The abstract socket the server listens on for session `scid`.
pub fn socket_name(scid: u32) -> String {
    format!("scrcpy_{scid:08x}")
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
        h[0..8].copy_from_slice(&((1u64 << 61) | 123_456).to_be_bytes());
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
    fn annex_b_splits_on_both_start_codes() {
        let units = split_annex_b(STREAM);
        assert_eq!(
            units,
            vec![
                &[0x67, 0x42, 0x00, 0x1f][..],
                &[0x68, 0xce, 0x3c, 0x80][..],
                &[0x65, 0x88, 0x84][..],
                &[0x06, 0x05][..],
            ]
        );
        assert_eq!(split_annex_b(&[0x12, 0x34]), Vec::<&[u8]>::new());
        assert_eq!(nal_type(units[2]), Some(5));
    }

    #[test]
    fn parameter_sets_need_both() {
        let (sps, pps) = parameter_sets(STREAM).unwrap();
        assert_eq!(sps, &[0x67, 0x42, 0x00, 0x1f]);
        assert_eq!(pps, &[0x68, 0xce, 0x3c, 0x80]);
        assert!(parameter_sets(&STREAM[..8]).is_none());
    }

    #[test]
    fn avcc_drops_parameter_sets_and_prefixes_lengths() {
        assert_eq!(
            annex_b_to_avcc(STREAM),
            vec![0, 0, 0, 3, 0x65, 0x88, 0x84, 0, 0, 0, 2, 0x06, 0x05]
        );
        assert_eq!(
            annex_b_to_avcc(&[0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x41, 0x9a]),
            vec![0, 0, 0, 2, 0x41, 0x9a]
        );
    }

    #[test]
    fn keycode_matches_control_msg_c() {
        assert_eq!(
            inject_keycode(KeyAction::Up, 66, 5, 0x41),
            vec![0, 1, 0, 0, 0, 66, 0, 0, 0, 5, 0, 0, 0, 0x41]
        );
    }

    #[test]
    fn text_is_length_prefixed_and_cut_on_a_char_boundary() {
        assert_eq!(
            inject_text("hello"),
            vec![1, 0, 0, 0, 5, b'h', b'e', b'l', b'l', b'o']
        );
        let long = format!("{}é", "a".repeat(299));
        let msg = inject_text(&long);
        assert_eq!(&msg[1..5], &299u32.to_be_bytes());
        assert_eq!(msg.len(), 5 + 299);
    }

    #[test]
    fn touch_matches_control_msg_c() {
        let msg = inject_touch(
            TouchAction::Move,
            POINTER_ID_GENERIC_FINGER,
            Position {
                x: 100,
                y: 200,
                width: 1080,
                height: 1920,
            },
            1.0,
            0,
            0,
        );
        assert_eq!(
            msg,
            vec![
                2, 2, // type, action
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, // pointer id
                0, 0, 0, 100, 0, 0, 0, 200, 0x04, 0x38, 0x07, 0x80, // position
                0xff, 0xff, // pressure 1.0
                0, 0, 0, 0, 0, 0, 0, 0, // action button, buttons
            ]
        );
        assert_eq!(msg.len(), 32);
    }

    #[test]
    fn scroll_normalizes_to_sixteen_notches() {
        let p = Position {
            x: 260,
            y: 1026,
            width: 1080,
            height: 1920,
        };
        let msg = inject_scroll(p, 16.0, -1.0, 0);
        assert_eq!(msg.len(), 21);
        assert_eq!(msg[0], 3);
        assert_eq!(&msg[1..5], &260i32.to_be_bytes());
        assert_eq!(&msg[13..15], &0x7fffi16.to_be_bytes());
        assert_eq!(&msg[15..17], &(-2048i16).to_be_bytes());
        // Beyond 16 notches clamps.
        let msg = inject_scroll(p, -40.0, 0.0, 0);
        assert_eq!(&msg[13..15], &(-32768i16).to_be_bytes());
    }

    #[test]
    fn fixed_point_matches_the_client() {
        assert_eq!(float_to_u16fp(0.0), 0);
        assert_eq!(float_to_u16fp(0.5), 0x8000);
        assert_eq!(float_to_u16fp(1.0), 0xffff);
        assert_eq!(float_to_i16fp(1.0), 0x7fff);
        assert_eq!(float_to_i16fp(-1.0), -0x8000);
        assert_eq!(float_to_i16fp(0.5), 0x4000);
    }

    #[test]
    fn back_or_screen_on_is_two_bytes() {
        assert_eq!(back_or_screen_on(KeyAction::Down), vec![4, 0]);
        assert_eq!(back_or_screen_on(KeyAction::Up), vec![4, 1]);
        assert_eq!(reset_video(), vec![17]);
    }

    #[test]
    fn text_chunks_fit_one_message_each() {
        let text = "x".repeat(650);
        let chunks = text_chunks(&text);
        assert_eq!(
            chunks.iter().map(|c| c.len()).collect::<Vec<_>>(),
            vec![300, 300, 50]
        );
        assert!(text_chunks("").is_empty());
    }

    #[test]
    fn only_ascii_text_is_injectable() {
        assert!(injectable_text("Hello, 100% sure!\n"));
        assert!(!injectable_text("你好"));
        assert!(!injectable_text("café"));
        assert!(!injectable_text("\u{1b}"));
        assert!(!injectable_text(""));
    }

    #[test]
    fn video_positions_follow_the_frame_and_its_orientation() {
        // Portrait 1080x2160 phone streamed at 544x1080.
        assert_eq!(
            to_video_position((540.0, 1080.0), (1080, 2160), (544, 1088)),
            Position {
                x: 272,
                y: 544,
                width: 544,
                height: 1088
            }
        );
        // The phone turned to landscape while the source size stays portrait.
        assert_eq!(
            to_video_position((2159.0, 0.0), (1080, 2160), (1088, 544)),
            Position {
                x: 1087,
                y: 0,
                width: 1088,
                height: 544
            }
        );
        // Points past the edge stay inside the frame.
        let p = to_video_position((-5.0, 99999.0), (1080, 2400), (488, 1080));
        assert_eq!((p.x, p.y), (0, 1079));
    }

    #[test]
    fn swipe_points_start_and_end_on_the_ends() {
        let pts = swipe_points((0.0, 100.0), (0.0, 0.0), 300, 16);
        assert_eq!(pts.first(), Some(&(0.0, 100.0)));
        assert_eq!(pts.last(), Some(&(0.0, 0.0)));
        assert_eq!(pts.len(), 19);
        assert_eq!(swipe_points((1.0, 1.0), (2.0, 2.0), 0, 16).len(), 2);
    }

    #[test]
    fn server_args_name_the_version_and_the_socket() {
        let args = server_args(0x1234abcd, 1080, 4_000_000);
        assert_eq!(args[0], "5.0.1");
        assert!(args.contains(&"scid=1234abcd".to_string()));
        assert!(args.contains(&"tunnel_forward=true".to_string()));
        assert!(args.contains(&"audio=false".to_string()));
        assert_eq!(socket_name(0x1234abcd), "scrcpy_1234abcd");
        assert_eq!(socket_name(7), "scrcpy_00000007");
    }
}
