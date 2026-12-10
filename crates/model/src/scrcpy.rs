//! The scrcpy v5.0.1 wire protocol, as the official client speaks it
//! (`app/src/server.c`, `demuxer.c`, `control_msg.c`): the video stream's
//! headers, H.264 Annex B to AVCC framing for VideoToolbox, and the control
//! messages that inject touches, keys, scrolls and text.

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

/// The longest text one `SET_CLIPBOARD` message carries, in UTF-8 bytes
/// (`SC_CONTROL_MSG_CLIPBOARD_TEXT_MAX_LENGTH = (1 << 18) - 14`).
pub const SET_CLIPBOARD_MAX_LEN: usize = (1 << 18) - 14;

/// Safe per-chunk ceiling for `SET_CLIPBOARD` pastes, in UTF-8 bytes. Keeping
/// each write well under the 256 KiB wire maximum avoids tripping the control
/// socket write timeout over high-latency Wi-Fi or mesh links.
pub const SET_CLIPBOARD_CHUNK_LEN: usize = 32 * 1024;

/// `ControlMessage.SEQUENCE_INVALID`: tell scrcpy-server no clipboard ack is
/// requested.
pub const CLIPBOARD_SEQUENCE_INVALID: u64 = 0;

/// Pointer ids the client reserves (`control_msg.h`).
pub const POINTER_ID_MOUSE: u64 = u64::MAX;
pub const POINTER_ID_GENERIC_FINGER: u64 = u64::MAX - 1;
pub const POINTER_ID_VIRTUAL_FINGER: u64 = u64::MAX - 2;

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

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

// MARK: H.264 framing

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

/// Split an Annex B byte stream at its `00 00 01` / `00 00 00 01` start
/// codes. Bytes before the first start code and empty units are dropped;
/// trailing zero bytes of each unit belong to the next start code.
pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    for_each_annex_b_nal(data, |nal| units.push(nal));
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

/// Whether an Annex B packet carries an H.264 IDR (key frame) slice.
pub fn contains_idr(data: &[u8]) -> bool {
    split_annex_b(data)
        .into_iter()
        .any(|nal| nal_type(nal) == Some(NAL_IDR))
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

    /// Inspect an Annex B packet for SPS/PPS NAL units. Returns `Some((sps, pps))`
    /// whenever the packet carried at least one parameter set and both SPS and PPS
    /// are now available.
    pub fn update(&mut self, data: &[u8]) -> Option<(&[u8], &[u8])> {
        let mut saw_param = false;
        for nal in split_annex_b(data) {
            match nal_type(nal) {
                Some(NAL_SPS) => {
                    self.sps = Some(nal.to_vec());
                    saw_param = true;
                }
                Some(NAL_PPS) => {
                    self.pps = Some(nal.to_vec());
                    saw_param = true;
                }
                _ => {}
            }
        }
        if !saw_param {
            return None;
        }
        self.pair()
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
/// (bounded by `max_skip` so a wedged encoder still triggers recovery).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyframeResync {
    awaiting: bool,
    skipped: u32,
    max_skip: u32,
}

impl Default for KeyframeResync {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_SKIP)
    }
}

impl KeyframeResync {
    /// ~2 seconds of buffered 60 FPS P-frames before declaring the encoder wedged.
    pub const DEFAULT_MAX_SKIP: u32 = 120;

    pub const fn new(max_skip: u32) -> Self {
        Self {
            awaiting: false,
            skipped: 0,
            max_skip,
        }
    }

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
        if self.skipped > self.max_skip {
            self.awaiting = false;
            return ResyncAction::Exhausted;
        }
        ResyncAction::Skip
    }
}

/// Re-frame an Annex B packet as AVCC (each unit prefixed with its 4-byte
/// big-endian length), the form a `CMSampleBuffer` carries. Parameter sets
/// and access unit delimiters stay out: the format description holds the
/// former, and VideoToolbox needs neither in a sample.
pub fn annex_b_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for_each_annex_b_nal(data, |nal| {
        if !matches!(nal_type(nal), Some(NAL_SPS | NAL_PPS | NAL_AUD)) {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
    });
    out
}

/// Single-pass Annex B frame parser: updates `param_sets` (SPS/PPS), checks
/// for H.264 IDR slices, and writes length-prefixed AVCC media NAL units into
/// `avcc_out` while reusing `avcc_out`'s buffer allocation.
///
/// Returns `(param_changed, is_idr)` where `param_changed` is `true` when SPS
/// or PPS changed in `packet` and both SPS and PPS are now available.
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

// MARK: Control messages

const MSG_INJECT_KEYCODE: u8 = 0;
const MSG_INJECT_TEXT: u8 = 1;
const MSG_INJECT_TOUCH_EVENT: u8 = 2;
const MSG_INJECT_SCROLL_EVENT: u8 = 3;
const MSG_BACK_OR_SCREEN_ON: u8 = 4;
const MSG_SET_CLIPBOARD: u8 = 9;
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

/// `SET_CLIPBOARD`: 1-byte type (9), 8-byte BE sequence, 1-byte paste flag,
/// 4-byte BE UTF-8 length, and up to [`SET_CLIPBOARD_MAX_LEN`] bytes of UTF-8,
/// cut on a character boundary as `sc_control_msg_serialize` does.
/// With `paste = true`, `scrcpy-server` sets the Android clipboard through
/// Binder and injects `KEYCODE_PASTE` on Android 7.0+ without touching the
/// user's active IME.
pub fn set_clipboard(sequence: u64, paste: bool, text: &str) -> Vec<u8> {
    let text = &text[..utf8_truncation_index(text, SET_CLIPBOARD_MAX_LEN)];
    let mut buf = Vec::with_capacity(14 + text.len());
    buf.push(MSG_SET_CLIPBOARD);
    buf.extend_from_slice(&sequence.to_be_bytes());
    buf.push(u8::from(paste));
    buf.extend_from_slice(&(text.len() as u32).to_be_bytes());
    buf.extend_from_slice(text.as_bytes());
    buf
}

/// Validate that `text` contains no unsupported control characters (allowing
/// `\r`, `\n`, and `\t`) before dispatching a `SET_CLIPBOARD` paste.
pub fn validate_clipboard_text(text: &str) -> Result<(), String> {
    if text
        .chars()
        .any(|c| c.is_control() && c != '\r' && c != '\n' && c != '\t')
    {
        return Err("text has control characters that cannot be typed on the phone".into());
    }
    Ok(())
}

/// Normalize and validate arbitrary UTF-8 text (including Chinese, emoji, and
/// multiline text) for `SET_CLIPBOARD` paste, splitting across UTF-8 character
/// boundaries into [`SET_CLIPBOARD_CHUNK_LEN`] chunks.
pub fn clipboard_text_chunks(text: &str) -> Result<Vec<String>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    validate_clipboard_text(text)?;
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut rest = normalized.as_str();
    let mut out = Vec::new();
    while !rest.is_empty() {
        let cut = utf8_truncation_index(rest, SET_CLIPBOARD_CHUNK_LEN).max(1);
        let cut = (cut..=rest.len())
            .find(|&i| rest.is_char_boundary(i))
            .unwrap_or(rest.len());
        out.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    Ok(out)
}

/// `RESET_VIDEO`: 1 byte. The server restarts its encoder, which opens with
/// a fresh config packet and key frame.
pub fn reset_video() -> Vec<u8> {
    vec![MSG_RESET_VIDEO]
}

// MARK: Device messages (server -> client on control socket)

pub const DEVICE_MSG_TYPE_CLIPBOARD: u8 = 0;
pub const DEVICE_MSG_TYPE_ACK_CLIPBOARD: u8 = 1;
pub const DEVICE_MSG_TYPE_UHID_OUTPUT: u8 = 2;

/// Maximum payload length for a device message (`SC_DEVICE_MSG_MAX_SIZE`).
pub const DEVICE_MSG_MAX_SIZE: usize = 1 << 18;

/// One device message sent by `scrcpy-server` over the control socket
/// (`app/src/device_msg.c`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceMsg {
    /// Type 0: clipboard text sent by the device.
    Clipboard(String),
    /// Type 1: server completed `SET_CLIPBOARD` for `sequence`.
    AckClipboard(u64),
    /// Type 2: UHID output report.
    UhidOutput { id: u16, data: Vec<u8> },
}

/// Outcome of decoding one device message from the start of a byte stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceMsgParse {
    Message { msg: DeviceMsg, consumed: usize },
    Incomplete,
    Invalid(String),
}

/// Deserialize one server-to-client device message from the front of `buf`.
pub fn deserialize_device_msg(buf: &[u8]) -> DeviceMsgParse {
    if buf.is_empty() {
        return DeviceMsgParse::Incomplete;
    }
    match buf[0] {
        DEVICE_MSG_TYPE_CLIPBOARD => {
            if buf.len() < 5 {
                return DeviceMsgParse::Incomplete;
            }
            let len = be32(&buf[1..5]) as usize;
            if len > DEVICE_MSG_MAX_SIZE {
                return DeviceMsgParse::Invalid(format!(
                    "clipboard device message too large ({len} bytes)"
                ));
            }
            let total = 5 + len;
            if buf.len() < total {
                return DeviceMsgParse::Incomplete;
            }
            let text = String::from_utf8_lossy(&buf[5..total]).into_owned();
            DeviceMsgParse::Message {
                msg: DeviceMsg::Clipboard(text),
                consumed: total,
            }
        }
        DEVICE_MSG_TYPE_ACK_CLIPBOARD => {
            if buf.len() < 9 {
                return DeviceMsgParse::Incomplete;
            }
            let seq = be64(&buf[1..9]);
            DeviceMsgParse::Message {
                msg: DeviceMsg::AckClipboard(seq),
                consumed: 9,
            }
        }
        DEVICE_MSG_TYPE_UHID_OUTPUT => {
            if buf.len() < 5 {
                return DeviceMsgParse::Incomplete;
            }
            let id = u16::from_be_bytes([buf[1], buf[2]]);
            let size = u16::from_be_bytes([buf[3], buf[4]]) as usize;
            let total = 5 + size;
            if buf.len() < total {
                return DeviceMsgParse::Incomplete;
            }
            DeviceMsgParse::Message {
                msg: DeviceMsg::UhidOutput {
                    id,
                    data: buf[5..total].to_vec(),
                },
                consumed: total,
            }
        }
        other => DeviceMsgParse::Invalid(format!("unknown scrcpy device message type {other}")),
    }
}

/// Deserialize an `ACK_CLIPBOARD` message (type `1` + 8-byte BE sequence).
pub fn deserialize_ack_clipboard(buf: &[u8]) -> Option<u64> {
    match deserialize_device_msg(buf) {
        DeviceMsgParse::Message {
            msg: DeviceMsg::AckClipboard(seq),
            ..
        } => Some(seq),
        _ => None,
    }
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
/// which only knows printable ASCII (`\n` and `\t` inject `KEYCODE_ENTER` /
/// `KEYCODE_TAB`, submitting forms or moving focus, so they go through
/// clipboard paste instead).
pub fn injectable_text(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

/// Map a point in the phone's screen pixels (`source`, which may name the
/// natural portrait size while the phone shows landscape) to the video
/// frame's pixels (`video`). The source size is turned to the video's
/// orientation first, so a rotated phone still maps edge to edge.
pub fn to_video_position(point: (f64, f64), source: (u32, u32), video: (u32, u32)) -> Position {
    let (vw, vh) = (video.0.max(1), video.1.max(1));
    let (mut sw, mut sh) = (source.0.max(1), source.1.max(1));
    if (sw > sh) != (vw > vh) && sw != sh && vw != vh {
        std::mem::swap(&mut sw, &mut sh);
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
        "video_codec_options=i-frame-interval=2,max-bframes=0,priority=0".into(),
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
        assert!(injectable_text("Hello, 100% sure!"));
        assert!(!injectable_text("Hello\nworld"));
        assert!(!injectable_text("col1\tcol2"));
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
    fn set_clipboard_matches_control_msg_c_and_handles_unicode() {
        let msg = set_clipboard(0, true, "你好!");
        let expected_text = "你好!".as_bytes();
        assert_eq!(msg.len(), 14 + expected_text.len());
        assert_eq!(msg[0], 9);
        assert_eq!(&msg[1..9], &0u64.to_be_bytes());
        assert_eq!(msg[9], 1);
        assert_eq!(&msg[10..14], &(expected_text.len() as u32).to_be_bytes());
        assert_eq!(&msg[14..], expected_text);

        assert_eq!(
            clipboard_text_chunks("你好\r\n世界\r第二行\t🎉").unwrap(),
            vec!["你好\n世界\n第二行\t🎉".to_string()]
        );
        assert!(validate_clipboard_text("你好\r\n世界\t🎉").is_ok());
        assert!(validate_clipboard_text("bad\u{0}nul").is_err());
        assert!(clipboard_text_chunks("bad\u{0}nul").is_err());
        assert!(clipboard_text_chunks("bad\u{1b}esc").is_err());

        // Chunks stay within SET_CLIPBOARD_CHUNK_LEN (32 KiB) on UTF-8 boundaries.
        let big = "你".repeat(12_000); // 36,000 bytes
        let chunks = clipboard_text_chunks(&big).unwrap();
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|c| c.len() <= SET_CLIPBOARD_CHUNK_LEN));
        assert_eq!(chunks.concat(), big);
    }

    #[test]
    fn deserialize_ack_clipboard() {
        let mut ack = vec![DEVICE_MSG_TYPE_ACK_CLIPBOARD];
        ack.extend_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
        assert_eq!(
            super::deserialize_ack_clipboard(&ack),
            Some(0x0102_0304_0506_0708)
        );
        assert_eq!(
            deserialize_device_msg(&ack),
            DeviceMsgParse::Message {
                msg: DeviceMsg::AckClipboard(0x0102_0304_0506_0708),
                consumed: 9,
            }
        );
        // Truncated ACK is incomplete.
        assert_eq!(
            deserialize_device_msg(&ack[..8]),
            DeviceMsgParse::Incomplete
        );
        assert_eq!(super::deserialize_ack_clipboard(&ack[..8]), None);

        // Clipboard device message (type 0) followed by ACK_CLIPBOARD in one buffer.
        let mut stream = vec![DEVICE_MSG_TYPE_CLIPBOARD];
        let payload = "hello 世界".as_bytes();
        stream.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        stream.extend_from_slice(payload);
        stream.extend_from_slice(&ack);
        let first = deserialize_device_msg(&stream);
        assert_eq!(
            first,
            DeviceMsgParse::Message {
                msg: DeviceMsg::Clipboard("hello 世界".into()),
                consumed: 5 + payload.len(),
            }
        );
        let second = deserialize_device_msg(&stream[5 + payload.len()..]);
        assert_eq!(
            second,
            DeviceMsgParse::Message {
                msg: DeviceMsg::AckClipboard(0x0102_0304_0506_0708),
                consumed: 9,
            }
        );

        // Unknown type or oversized clipboard payload is invalid.
        assert!(matches!(
            deserialize_device_msg(&[99]),
            DeviceMsgParse::Invalid(_)
        ));
        let mut huge = vec![DEVICE_MSG_TYPE_CLIPBOARD];
        huge.extend_from_slice(&((DEVICE_MSG_MAX_SIZE as u32) + 1).to_be_bytes());
        assert!(matches!(
            deserialize_device_msg(&huge),
            DeviceMsgParse::Invalid(_)
        ));
    }

    #[test]
    fn parameter_sets_merge_across_packets_and_reset_on_session() {
        let sps_pkt = &[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f];
        let pps_pkt = &[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
        let sps2_pkt = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28];
        let pps2_pkt = &[0, 0, 0, 1, 0x68, 0xee, 0x38, 0x80];
        let p_frame = &[0, 0, 0, 1, 0x41, 0x9a, 0x01];

        let mut sets = ParameterSets::new();
        // Split SPS then PPS across two config packets.
        assert_eq!(sets.update(sps_pkt), None);
        assert_eq!(
            sets.update(pps_pkt),
            Some((&[0x67, 0x42, 0x00, 0x1f][..], &[0x68, 0xce, 0x3c, 0x80][..]))
        );
        // Non-parameter packet does not trigger reconfigure.
        assert_eq!(sets.update(p_frame), None);

        // New Header::Session clears cached sets so old SPS never pairs with new PPS.
        sets.reset();
        assert_eq!(sets.pair(), None);
        assert_eq!(sets.update(pps2_pkt), None);
        assert_eq!(
            sets.update(sps2_pkt),
            Some((&[0x67, 0x64, 0x00, 0x28][..], &[0x68, 0xee, 0x38, 0x80][..]))
        );
    }

    #[test]
    fn keyframe_resync_skips_buffered_p_frames_until_idr_or_cap() {
        let mut resync = KeyframeResync::new(3);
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
        assert_eq!(resync.on_packet(false), ResyncAction::Skip);
        assert_eq!(resync.on_packet(false), ResyncAction::Skip);
        assert_eq!(resync.on_packet(false), ResyncAction::Skip);
        assert_eq!(resync.on_packet(false), ResyncAction::Exhausted);
        assert!(!resync.is_awaiting());

        // IDR detection in Annex B stream.
        assert!(contains_idr(STREAM));
        assert!(!contains_idr(&[0, 0, 0, 1, 0x41, 0x9a]));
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
        assert_eq!(avcc, annex_b_to_avcc(STREAM));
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

    #[test]
    fn server_args_name_the_version_and_the_socket() {
        let args = server_args(0x1234abcd, 1080, 8_000_000);
        assert_eq!(args[0], "5.0.1");
        assert!(args.contains(&"scid=1234abcd".to_string()));
        assert!(args.contains(&"video_bit_rate=8000000".to_string()));
        assert!(args.contains(
            &"video_codec_options=i-frame-interval=2,max-bframes=0,priority=0".to_string()
        ));
        assert!(args.contains(&"tunnel_forward=true".to_string()));
        assert!(args.contains(&"audio=false".to_string()));
        assert_eq!(socket_name(0x1234abcd), "scrcpy_1234abcd");
        assert_eq!(socket_name(7), "scrcpy_00000007");
    }
}
