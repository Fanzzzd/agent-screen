//! Device messages the server sends back on the control socket.

#[cfg(not(test))]
use crate::prelude::*;
use crate::scrcpy::video::be32;
use crate::scrcpy::video::be64;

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

#[cfg(test)]
mod tests {
    use super::*;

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
        stream.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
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
        huge.extend_from_slice(&(u32::try_from(DEVICE_MSG_MAX_SIZE).unwrap() + 1).to_be_bytes());
        assert!(matches!(
            deserialize_device_msg(&huge),
            DeviceMsgParse::Invalid(_)
        ));
    }
}
