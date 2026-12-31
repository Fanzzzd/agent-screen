//! The scrcpy wire protocol of [`SERVER_VERSION`], as the official client speaks it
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
    SET_CLIPBOARD_MAX_LEN, TouchAction, clipboard_text_chunks, float_to_i16fp, float_to_u16fp,
    inject_keycode, inject_scroll, inject_text, inject_touch, injectable_text, reset_video,
    set_clipboard, text_chunks, utf8_truncation_index, validate_clipboard_text,
};
pub use self::device_msg::{
    DEVICE_MSG_MAX_SIZE, DEVICE_MSG_TYPE_ACK_CLIPBOARD, DEVICE_MSG_TYPE_CLIPBOARD,
    DEVICE_MSG_TYPE_UHID_OUTPUT, DeviceMsg, DeviceMsgParse, deserialize_device_msg,
};
pub use self::geom_args::{server_args, socket_name, swipe_points, to_video_position};
pub use self::video::{
    CODEC_H264, DEVICE_NAME_LEN, HEADER_LEN, Header, KeyframeResync, NAL_AUD, NAL_IDR, NAL_PPS,
    NAL_SPS, ParameterSets, ResyncAction, nal_type, parse_annex_b_frame_into, parse_device_name,
    parse_header,
};

/// The server version the client names on its command line. The server
/// refuses to start for any other. `apps/macos/scripts/scrcpy.sh` fetches it.
pub const SERVER_VERSION: &str = "5.2";

#[cfg(test)]
mod tests {
    use super::SERVER_VERSION;

    #[test]
    fn the_bundled_server_is_the_version_the_client_names() {
        let script = include_str!("../../../../apps/macos/scripts/scrcpy.sh");
        let pin = format!("version={SERVER_VERSION}");
        assert!(script.lines().any(|l| l == pin), "scrcpy.sh lacks {pin}");

        let notices = include_str!("../../../../THIRD_PARTY_NOTICES.md");
        let named = format!("`scrcpy-server` v{SERVER_VERSION} from");
        assert!(
            notices.contains(&named),
            "THIRD_PARTY_NOTICES.md lacks {named}"
        );
    }
}
