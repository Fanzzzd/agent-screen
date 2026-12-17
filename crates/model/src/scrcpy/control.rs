//! Control messages the client sends: touches, keys, scrolls, text and
//! clipboard, encoded as `control_msg.c` does.

/// The longest text one `INJECT_TEXT` message carries, in UTF-8 bytes.
#[cfg(not(test))]
use crate::prelude::*;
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
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the input is clamped to [0, 1] and the result to 0xffff"
)]
pub fn float_to_u16fp(f: f32) -> u16 {
    let u = (f.clamp(0.0, 1.0) * 65536.0) as u32;
    u.min(0xffff) as u16
}

/// `sc_float_to_i16fp`: `[-1, 1]` to signed 16-bit fixed point.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the input is clamped to [-1, 1] and the result to 0x7fff"
)]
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
#[expect(
    clippy::cast_possible_truncation,
    reason = "the text is cut to INJECT_TEXT_MAX_LEN bytes"
)]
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
#[expect(
    clippy::cast_possible_truncation,
    reason = "the text is cut to SET_CLIPBOARD_MAX_LEN bytes"
)]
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

#[cfg(test)]
mod tests;
