//! The scrcpy v5.0.1 wire protocol, as the official client speaks it
//! (`app/src/server.c`, `demuxer.c`, `control_msg.c`): the video stream's
//! headers, H.264 Annex B to AVCC framing for `VideoToolbox`, and the control
//! messages that inject touches, keys, scrolls and text.

mod control;
mod device_msg;
mod geom_args;
mod video;

pub use self::control::{
    CLIPBOARD_SEQUENCE_INVALID, INJECT_TEXT_MAX_LEN, KeyAction, POINTER_ID_GENERIC_FINGER,
    POINTER_ID_MOUSE, POINTER_ID_VIRTUAL_FINGER, Position, SET_CLIPBOARD_CHUNK_LEN,
    SET_CLIPBOARD_MAX_LEN, TouchAction, back_or_screen_on, clipboard_text_chunks, float_to_i16fp,
    float_to_u16fp, inject_keycode, inject_scroll, inject_text, inject_touch, injectable_text,
    reset_video, set_clipboard, text_chunks, utf8_truncation_index, validate_clipboard_text,
};
pub use self::device_msg::{
    DEVICE_MSG_MAX_SIZE, DEVICE_MSG_TYPE_ACK_CLIPBOARD, DEVICE_MSG_TYPE_CLIPBOARD,
    DEVICE_MSG_TYPE_UHID_OUTPUT, DeviceMsg, DeviceMsgParse, deserialize_ack_clipboard,
    deserialize_device_msg,
};
pub use self::geom_args::{server_args, socket_name, swipe_points, to_video_position};
pub use self::video::{
    CODEC_H264, DEVICE_NAME_LEN, HEADER_LEN, Header, KeyframeResync, NAL_AUD, NAL_IDR, NAL_PPS,
    NAL_SPS, ParameterSets, ResyncAction, annex_b_to_avcc, contains_idr, nal_type, parameter_sets,
    parse_annex_b_frame_into, parse_device_name, parse_header, split_annex_b,
};

/// The server version the client names on its command line. The server
/// refuses to start for any other.
pub const SERVER_VERSION: &str = "5.0.1";
