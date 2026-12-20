//! Pure protocol helpers for loopback CDP: RFC 3174 SHA-1 handshake accept
//! computation, bounded HTTP line reading with overall deadline, and Win32 VK
//! to CDP key/button mappings.

use crate::win::windows::MouseButton;
use base64::Engine as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub(super) fn remaining_until(deadline: Instant) -> io::Result<Duration> {
    let now = Instant::now();
    if now >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "CDP operation exceeded deadline",
        ));
    }
    Ok(deadline.saturating_duration_since(now))
}

/// Write `buf` completely and flush while recomputing the socket write timeout
/// before every underlying syscall so slow peers cannot exceed `deadline`.
pub(super) fn write_all_deadline(
    writer: &mut TcpStream,
    mut buf: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buf.is_empty() {
        let rem = remaining_until(deadline)?;
        writer.set_write_timeout(Some(rem))?;
        match writer.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer to CDP stream",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    let rem = remaining_until(deadline)?;
    writer.set_write_timeout(Some(rem))?;
    writer.flush()
}

/// Fill `buf` completely while recomputing the socket read timeout before every
/// underlying read so incremental trickle responses cannot exceed `deadline`.
pub(super) fn read_exact_deadline(
    reader: &mut BufReader<TcpStream>,
    mut buf: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buf.is_empty() {
        if reader.buffer().is_empty() {
            let rem = remaining_until(deadline)?;
            reader.get_ref().set_read_timeout(Some(rem))?;
        }
        match reader.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF reading CDP stream",
                ));
            }
            Ok(n) => buf = &mut buf[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Read a single `\n`-terminated line without ever allocating more than `max_bytes`
/// and while enforcing `deadline` on the underlying `TcpStream`.
pub(super) fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    deadline: Instant,
) -> io::Result<String> {
    let mut out = Vec::new();
    loop {
        let rem = remaining_until(deadline)?;
        reader.get_ref().set_read_timeout(Some(rem))?;
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "CDP HTTP header line exceeds size limit",
                ));
            }
            out.extend_from_slice(&buf[..take]);
            reader.consume(take);
            break;
        }
        let take = buf.len();
        if out.len().saturating_add(take) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "CDP HTTP header line exceeds size limit",
            ));
        }
        out.extend_from_slice(buf);
        reader.consume(take);
    }
    String::from_utf8(out).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "CDP HTTP header line is not valid UTF-8",
        )
    })
}

pub(super) fn cdp_button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

pub(super) fn cdp_button_mask(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
    }
}

pub(super) fn cdp_key_names(vk: u16) -> (String, String) {
    match vk {
        0x0D => ("Enter".into(), "Enter".into()),
        0x1B => ("Escape".into(), "Escape".into()),
        0x09 => ("Tab".into(), "Tab".into()),
        0x20 => (" ".into(), "Space".into()),
        0x08 => ("Backspace".into(), "Backspace".into()),
        0x2E => ("Delete".into(), "Delete".into()),
        0x25 => ("ArrowLeft".into(), "ArrowLeft".into()),
        0x26 => ("ArrowUp".into(), "ArrowUp".into()),
        0x27 => ("ArrowRight".into(), "ArrowRight".into()),
        0x28 => ("ArrowDown".into(), "ArrowDown".into()),
        0x24 => ("Home".into(), "Home".into()),
        0x23 => ("End".into(), "End".into()),
        0x21 => ("PageUp".into(), "PageUp".into()),
        0x22 => ("PageDown".into(), "PageDown".into()),
        0x41..=0x5A => {
            let ch = char::from(u8::try_from(vk).unwrap_or(b'A'));
            (ch.to_ascii_lowercase().to_string(), format!("Key{ch}"))
        }
        0x30..=0x39 => {
            let ch = char::from(u8::try_from(vk).unwrap_or(b'0'));
            (ch.to_string(), format!("Digit{ch}"))
        }
        0x70..=0x7B => {
            let num = vk - 0x6F;
            (format!("F{num}"), format!("F{num}"))
        }
        _ => ("Unidentified".into(), String::new()),
    }
}

/// Compute RFC 6455 `Sec-WebSocket-Accept = base64(SHA-1(key || WS_GUID))`.
pub fn websocket_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&input);
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// Minimal pure-Rust RFC 3174 SHA-1 used exclusively for RFC 6455 WebSocket handshake.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (idx, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            words[idx] = u32::from_be_bytes(*word);
        }
        for idx in 16..80 {
            words[idx] = (words[idx - 3] ^ words[idx - 8] ^ words[idx - 14] ^ words[idx - 16])
                .rotate_left(1);
        }
        let [mut reg0, mut reg1, mut reg2, mut reg3, mut reg4] = state;
        for (round, &word) in words.iter().enumerate() {
            let (mix, constant) = match round {
                0..=19 => ((reg1 & reg2) | ((!reg1) & reg3), 0x5A82_7999),
                20..=39 => (reg1 ^ reg2 ^ reg3, 0x6ED9_EBA1),
                40..=59 => ((reg1 & reg2) | (reg1 & reg3) | (reg2 & reg3), 0x8F1B_BCDC),
                _ => (reg1 ^ reg2 ^ reg3, 0xCA62_C1D6),
            };
            let next = reg0
                .rotate_left(5)
                .wrapping_add(mix)
                .wrapping_add(reg4)
                .wrapping_add(constant)
                .wrapping_add(word);
            reg4 = reg3;
            reg3 = reg2;
            reg2 = reg1.rotate_left(30);
            reg1 = reg0;
            reg0 = next;
        }
        state[0] = state[0].wrapping_add(reg0);
        state[1] = state[1].wrapping_add(reg1);
        state[2] = state[2].wrapping_add(reg2);
        state[3] = state[3].wrapping_add(reg3);
        state[4] = state[4].wrapping_add(reg4);
    }

    let mut out = [0u8; 20];
    for (idx, word) in state.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}
