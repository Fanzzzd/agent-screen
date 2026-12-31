//! Mapping phone points into the video frame, and the server's launch
//! arguments and socket name.

#[cfg(not(test))]
use crate::prelude::*;
use crate::scrcpy::Position;
use crate::scrcpy::SERVER_VERSION;

/// Map a point in the phone's screen pixels (`source`, which may name the
/// natural portrait size while the phone shows landscape) to the video
/// frame's pixels (`video`). The source size is turned to the video's
/// orientation first, so a rotated phone still maps edge to edge.
#[expect(
    clippy::cast_possible_truncation,
    reason = "coordinates are clamped to the video size, which fits in u16"
)]
pub fn to_video_position(point: (f64, f64), source: (u32, u32), video: (u32, u32)) -> Position {
    let (vw, vh) = (video.0.max(1), video.1.max(1));
    let (mut sw, mut sh) = (source.0.max(1), source.1.max(1));
    if (sw > sh) != (vw > vh) && sw != sh && vw != vh {
        core::mem::swap(&mut sw, &mut sh);
    }
    let x = (point.0 * f64::from(vw) / f64::from(sw)).round();
    let y = (point.1 * f64::from(vh) / f64::from(sh)).round();
    Position {
        x: (x as i64).clamp(0, i64::from(vw) - 1) as i32,
        y: (y as i64).clamp(0, i64::from(vh) - 1) as i32,
        width: vw.min(u32::from(u16::MAX)) as u16,
        height: vh.min(u32::from(u16::MAX)) as u16,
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
            #[expect(
                clippy::cast_precision_loss,
                reason = "a swipe has far fewer than 2^52 steps"
            )]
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
        let args = server_args(0x1234_abcd, 1080, 8_000_000);
        assert_eq!(args[0], SERVER_VERSION);
        assert!(args.contains(&"scid=1234abcd".to_string()));
        assert!(args.contains(&"video_bit_rate=8000000".to_string()));
        assert!(args.contains(
            &"video_codec_options=i-frame-interval=2,max-bframes=0,priority=0".to_string()
        ));
        assert!(args.contains(&"tunnel_forward=true".to_string()));
        assert!(args.contains(&"audio=false".to_string()));
        assert_eq!(socket_name(0x1234_abcd), "scrcpy_1234abcd");
        assert_eq!(socket_name(7), "scrcpy_00000007");
    }
}
