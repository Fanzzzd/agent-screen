//! `debugIosCd` `gate`: stream the phone's screen for a while, swiping
//! (or sending empty HID reports), and judge frame rate, gaps, decode
//! errors, HID latency, input-to-frame latency, memory and CPU against the
//! Phase 2 bars.

use super::super::input::{CdInput, percentile};
use super::super::session::{self, TunnelConn};
use super::super::video::{self, CdVideoStream, FrameCallback, StreamNegotiationMeta, VideoStats};
use super::{arg_ddi_dir, open_mounted, resolve_udid};
use agent_screen_model::ios_coredevice::missing_required_services;
use idevice::services::core_device::hid::{TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE};
use serde_json::{Map, Value, json};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const GATE_DEFAULT_SECONDS: u32 = 30;
const GATE_MIN_SECONDS: u32 = 5;
const GATE_MAX_SECONDS: u32 = 180;
/// Swipe steps per 500 ms drag.
const SWIPE_STEPS: u32 = 30;
const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

struct GateFrameRecord {
    t_secs: f64,
    width: u32,
    height: u32,
    iosurface: bool,
    strip_hash: u64,
}

type Frames = Arc<Mutex<Vec<GateFrameRecord>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the input loop measured.
#[derive(Default)]
struct GateSamples {
    hid_send_ms: Vec<f64>,
    swipe_windows: Vec<(f64, f64)>,
    input_to_frame_ms: Vec<f64>,
}

/// What the gate was asked for.
struct GateArgs {
    seconds: u32,
    no_swipe: bool,
}

/// Process memory and CPU at one moment.
struct Usage {
    rss_bytes: u64,
    cpu_secs: f64,
}

pub(super) async fn op_gate(args: &Map<String, Value>) -> Result<Value, String> {
    let t_run = Instant::now();
    let usage_start = Usage::now();

    let udid = resolve_udid(args).await?;
    let gate = GateArgs {
        seconds: args
            .get("seconds")
            .and_then(Value::as_u64)
            .map_or(GATE_DEFAULT_SECONDS, |s| {
                u32::try_from(s).unwrap_or(GATE_MAX_SECONDS)
            })
            .clamp(GATE_MIN_SECONDS, GATE_MAX_SECONDS),
        no_swipe: args
            .get("noSwipe")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let explicit_dir = arg_ddi_dir(args);

    // Pause any existing session on this UDID so the gate has exclusive displayservice ownership.
    let _stopped_prev = session::stop(&udid).await;

    let (mut tunnel, _report) = Box::pin(open_mounted(
        &udid,
        explicit_dir.as_deref(),
        false,
        Arc::new(|_| {}),
    ))
    .await?;

    let missing = missing_required_services(tunnel.handshake.services.keys().map(String::as_str));
    if !missing.is_empty() {
        tunnel.close().await;
        return Err(format!(
            "missing required CoreDevice services after mount: {}",
            missing.join(", ")
        ));
    }

    let frames: Frames = Arc::new(Mutex::new(Vec::new()));
    let stream_t0: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let started = Box::pin(start_media(
        &udid,
        &mut tunnel,
        frame_recorder(frames.clone(), stream_t0.clone()),
    ))
    .await;
    let (stream, mut hid) = match started {
        Ok(media) => media,
        Err(err) => {
            tunnel.close().await;
            return Err(err);
        }
    };
    let t_start = stream.started_at();
    *lock(&stream_t0) = Some(t_start);

    let hid_surfaces = Box::pin(hid.connected_surface_count()).await.unwrap_or(0);
    let mut samples = GateSamples::default();
    let loop_res = if gate.no_swipe {
        Box::pin(idle_loop(&mut hid, gate.seconds, &mut samples)).await
    } else {
        Box::pin(swipe_loop(
            &mut hid,
            gate.seconds,
            t_start,
            &frames,
            &mut samples,
        ))
        .await
    };

    let stats = stream.stats().clone();
    let negotiation = stream.negotiation().clone();
    let dims_cur = stats.dims().unwrap_or((1179, 2556));
    Box::pin(hid.shutdown(dims_cur)).await;
    Box::pin(stream.stop()).await;
    tunnel.close().await;

    loop_res?;

    let all_frames = lock(&frames);
    Ok(report(
        &udid,
        &gate,
        &all_frames,
        &samples,
        &stats,
        &negotiation,
        hid_surfaces,
        &usage_start,
        t_run,
    ))
}

/// A frame callback that logs each frame's time, size and centre-strip hash.
fn frame_recorder(frames: Frames, stream_t0: Arc<Mutex<Option<Instant>>>) -> FrameCallback {
    Arc::new(move |pb| {
        let now = Instant::now();
        let (strip_hash, _luma_sum, width, height, iosurface) =
            video::center_strip_hash_and_luma(&pb);
        let base = lock(&stream_t0).unwrap_or(now);
        let t_secs = now.saturating_duration_since(base).as_secs_f64();
        lock(&frames).push(GateFrameRecord {
            t_secs,
            width,
            height,
            iosurface,
            strip_hash,
        });
    })
}

/// Start the display stream, then the HID clients.
async fn start_media(
    udid: &str,
    tunnel: &mut TunnelConn,
    cb: FrameCallback,
) -> Result<(CdVideoStream, CdInput), String> {
    let stream = Box::pin(CdVideoStream::start(
        udid,
        &mut tunnel.handle,
        &mut tunnel.handshake,
        &tunnel.host_ip,
        &tunnel.peer_ip,
        Some(cb),
    ))
    .await?;
    match Box::pin(CdInput::connect(
        udid,
        &mut tunnel.handle,
        &mut tunnel.handshake,
    ))
    .await
    {
        Ok(hid) => Ok((stream, hid)),
        Err(err) => {
            Box::pin(stream.stop()).await;
            Err(err)
        }
    }
}

/// Send an empty multitouch report every 250 ms.
async fn idle_loop(
    hid: &mut CdInput,
    seconds: u32,
    samples: &mut GateSamples,
) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(u64::from(seconds));
    while Instant::now() < end {
        samples
            .hid_send_ms
            .push(Box::pin(hid.send_empty_multitouch()).await?);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

/// Fable §2a: every 2 s, one 500 ms horizontal drag of 30 samples alternating direction.
async fn swipe_loop(
    hid: &mut CdInput,
    seconds: u32,
    t_start: Instant,
    frames: &Frames,
    samples: &mut GateSamples,
) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(u64::from(seconds));
    let mut dir_left = true;
    while Instant::now() + Duration::from_millis(600) < end {
        let base_hash = lock(frames).last().map(|f| f.strip_hash);
        let (x0, x1) = if dir_left {
            (52_000u16, 13_000u16)
        } else {
            (13_000u16, 52_000u16)
        };
        let w_start = t_start.elapsed().as_secs_f64();
        let first_move_t = Box::pin(swipe_once(hid, x0, x1, t_start, samples)).await?;
        let w_end = t_start.elapsed().as_secs_f64() + 0.35;
        samples.swipe_windows.push((w_start, w_end));

        tokio::time::sleep(Duration::from_millis(1450)).await;

        if let (Some(bh), Some(fmt)) = (base_hash, first_move_t)
            && let Some(changed) = lock(frames)
                .iter()
                .find(|f| f.t_secs >= fmt && f.strip_hash != bh)
        {
            samples
                .input_to_frame_ms
                .push((changed.t_secs - fmt) * 1000.0);
        }
        dir_left = !dir_left;
    }
    Ok(())
}

/// One drag from `x0` to `x1` at mid height; the time of its first move.
async fn swipe_once(
    hid: &mut CdInput,
    x0: u16,
    x1: u16,
    t_start: Instant,
    samples: &mut GateSamples,
) -> Result<Option<f64>, String> {
    let y = 32_768u16;
    let mut first_move_t = None;
    for i in 0..=SWIPE_STEPS {
        let frac = f64::from(i) / f64::from(SWIPE_STEPS);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the point lies between x0 and x1, both u16"
        )]
        let x = (f64::from(x0) + (f64::from(x1) - f64::from(x0)) * frac).round() as u16;
        samples
            .hid_send_ms
            .push(Box::pin(hid.send_raw_touch(TOUCHSCREEN_STATE_CONTACT, x, y)).await?);
        if i == 1 {
            first_move_t = Some(t_start.elapsed().as_secs_f64());
        }
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    samples
        .hid_send_ms
        .push(Box::pin(hid.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, x1, y)).await?);
    Ok(first_move_t)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "frame counts and byte totals stay far below 2^52"
)]
fn as_f64(n: u64) -> f64 {
    n as f64
}

fn count_f64(n: usize) -> f64 {
    as_f64(u64::try_from(n).unwrap_or(u64::MAX))
}

/// Frames per second in each second (idle) or each swipe window, and the
/// longest gap between frames, in ms.
fn frame_rate(
    frames: &[GateFrameRecord],
    gate: &GateArgs,
    windows: &[(f64, f64)],
) -> (Vec<f64>, f64) {
    let mut bucket_fps = Vec::<f64>::new();
    let mut max_gap_ms = 0.0f64;
    if gate.no_swipe {
        for sec in 1..gate.seconds {
            let (s0, s1) = (f64::from(sec), f64::from(sec + 1));
            let cnt = frames
                .iter()
                .filter(|f| f.t_secs >= s0 && f.t_secs < s1)
                .count();
            bucket_fps.push(count_f64(cnt));
        }
        for pair in frames.windows(2) {
            max_gap_ms = max_gap_ms.max((pair[1].t_secs - pair[0].t_secs) * 1000.0);
        }
    } else {
        for &(w0, w1) in windows {
            let in_win: Vec<f64> = frames
                .iter()
                .filter(|f| f.t_secs >= w0 && f.t_secs <= w1)
                .map(|f| f.t_secs)
                .collect();
            let dur = (w1 - w0).max(0.1);
            bucket_fps.push(count_f64(in_win.len()) / dur);
            for pair in in_win.windows(2) {
                max_gap_ms = max_gap_ms.max((pair[1] - pair[0]) * 1000.0);
            }
        }
    }
    (bucket_fps, max_gap_ms)
}

#[expect(
    clippy::too_many_arguments,
    reason = "one report from the gate's separate measurements"
)]
fn report(
    udid: &str,
    gate: &GateArgs,
    frames: &[GateFrameRecord],
    samples: &GateSamples,
    stats: &VideoStats,
    negotiation: &StreamNegotiationMeta,
    hid_surfaces: usize,
    usage_start: &Usage,
    t_run: Instant,
) -> Value {
    let usage_end = Usage::now();
    let wall_secs = t_run.elapsed().as_secs_f64();
    let cpu_pct = ((usage_end.cpu_secs - usage_start.cpu_secs) / wall_secs.max(0.001)) * 100.0;
    let rss_growth_mb =
        as_f64(usage_end.rss_bytes.saturating_sub(usage_start.rss_bytes)) / BYTES_PER_MB;

    let first_frame_ms = stats.first_frame_ms();
    let dims = frames
        .last()
        .map(|f| json!([f.width, f.height, f.iosurface]));
    let (bucket_fps, max_gap_ms) = frame_rate(frames, gate, &samples.swipe_windows);

    let decoded_ok = stats.frames_decoded.load(Ordering::Relaxed);
    let decode_errors = stats.decode_errors.load(Ordering::Relaxed);
    let keyframe_requests = stats.keyframe_requests.load(Ordering::Relaxed);
    let fps_median = percentile(&bucket_fps, 0.5);
    let fps_min = bucket_fps.iter().copied().fold(f64::INFINITY, f64::min);
    let fps_min_val = if fps_min.is_finite() { fps_min } else { 0.0 };
    let fps_max = bucket_fps.iter().copied().fold(0.0f64, f64::max);
    let hid_send_p95_ms = percentile(&samples.hid_send_ms, 0.95);

    let passed = first_frame_ms.is_some_and(|ms| ms <= 1500.0)
        && (gate.no_swipe || (fps_median >= 55.0 && fps_min_val >= 45.0))
        && max_gap_ms <= 500.0
        && decode_errors == 0
        && decoded_ok > 0
        && keyframe_requests <= 1
        && hid_send_p95_ms <= 5.0
        && rss_growth_mb < 30.0
        && cpu_pct < 35.0;

    json!({
        "op": "gate",
        "udid": udid,
        "seconds": gate.seconds,
        "no_swipe": gate.no_swipe,
        "audio_meta": { "keys": negotiation.audio_keys },
        "video_meta": {
            "keys": negotiation.video_keys,
            "stream_groups": negotiation.video_stream_groups,
        },
        "hid_surfaces": hid_surfaces,
        "rtp_packets": stats.rtp_packets.load(Ordering::Relaxed),
        "rtcp_in": stats.rtcp_in.load(Ordering::Relaxed),
        "rctl_sent": stats.rctl_sent.load(Ordering::Relaxed),
        "frame_acks_sent": stats.frame_acks_sent.load(Ordering::Relaxed),
        "decoded_ok": decoded_ok,
        "decode_errors": decode_errors,
        "keyframe_requests": keyframe_requests,
        "first_frame_ms": first_frame_ms,
        "dims": dims,
        "swipe_windows": samples.swipe_windows.len(),
        "fps_median": fps_median,
        "fps_min": fps_min_val,
        "fps_max": fps_max,
        "max_gap_ms": max_gap_ms,
        "hid_send_count": samples.hid_send_ms.len(),
        "hid_send_p50_ms": percentile(&samples.hid_send_ms, 0.5),
        "hid_send_p95_ms": hid_send_p95_ms,
        "hid_send_max_ms": samples.hid_send_ms.iter().copied().fold(0.0f64, f64::max),
        "input_to_frame_samples": samples.input_to_frame_ms.len(),
        "input_to_frame_p50_ms": percentile(&samples.input_to_frame_ms, 0.5),
        "input_to_frame_p95_ms": percentile(&samples.input_to_frame_ms, 0.95),
        "rss_start_mb": as_f64(usage_start.rss_bytes) / BYTES_PER_MB,
        "rss_end_mb": as_f64(usage_end.rss_bytes) / BYTES_PER_MB,
        "rss_growth_mb": rss_growth_mb,
        "cpu_pct_one_core": cpu_pct,
        "passed": passed,
    })
}

impl Usage {
    /// This process's peak resident size and user + system CPU time.
    fn now() -> Self {
        // SAFETY: `rusage` is plain old data, so all zeroes is a valid value.
        let mut info: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid, writable `rusage` for the call.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut info) } != 0 {
            return Self {
                rss_bytes: 0,
                cpu_secs: 0.0,
            };
        }
        Self {
            rss_bytes: u64::try_from(info.ru_maxrss).unwrap_or(0),
            cpu_secs: timeval_secs(info.ru_utime) + timeval_secs(info.ru_stime),
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "process CPU seconds stay far below 2^52"
)]
fn timeval_secs(tv: libc::timeval) -> f64 {
    tv.tv_sec as f64 + f64::from(tv.tv_usec) / 1e6
}
