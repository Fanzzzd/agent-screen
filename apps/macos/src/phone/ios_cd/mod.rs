//! iOS 27+ zero-Xcode, zero-WDA CoreDevice control engine (ADR 0037).
//!
//! Powered by pure-Rust `idevice` over stock macOS `/var/run/usbmuxd`:
//! `CoreDeviceProxy` -> `jktcp` userspace TCP/UDP tunnel (`mss = 1440`) ->
//! `CryptexdClient` + Apple TSS `27B52` DDI mount -> `DisplayServiceClient`
//! plaintext RTP/HEVC decoded via VideoToolbox + `UniversalHidServiceClient`
//! / `IndigoHidClient` / `PasteboardServiceClient` / `ScreenCaptureServiceClient`.

#![deny(clippy::let_underscore_must_use)]

pub(crate) mod ddi;
pub(crate) mod input;
pub(crate) mod pair;
pub(crate) mod session;
pub(crate) mod video;

use agent_screen_model::ios_coredevice::{InstalledDdi, missing_required_services};
use idevice::services::core_device::hid::{TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE};
use idevice::services::rsd::RsdHandshake;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GATE_DEFAULT_SECONDS: u64 = 30;
const GATE_MIN_SECONDS: u64 = 5;
const GATE_MAX_SECONDS: u64 = 180;

/// `e2e`-only debug hook for exercising the CoreDevice engine in isolation
/// during Phase 2 Track E and Phase 4 clean-customer gates.
///
/// Supported ops: `"status"`, `"mount"`, `"gate"`, `"screenshot"`, `"stop"`, `"debug"`.
pub(crate) fn debug_handle(op: &str, args: &Map<String, Value>) -> Result<Value, String> {
    match op {
        "status" => session::rt().block_on(op_status(args)),
        "mount" => session::rt().block_on(op_mount(args)),
        "gate" => session::rt().block_on(op_gate(args)),
        "screenshot" => session::rt().block_on(op_screenshot(args)),
        "stop" => session::rt().block_on(op_stop(args)),
        "debug" => Ok(op_debug()),
        other => Err(format!(
            "unknown debugIosCd op '{other}' (expected status, mount, gate, screenshot, stop, or debug)"
        )),
    }
}

async fn resolve_udid(args: &Map<String, Value>) -> Result<String, String> {
    if let Some(udid) = args
        .get("udid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(udid.to_string());
    }
    let udids = pair::list_usb_udids()
        .await
        .map_err(|e| format!("failed to list USB iPhones via usbmuxd: {e}"))?;
    udids
        .into_iter()
        .next()
        .ok_or_else(|| "no USB iPhone found in usbmuxd; plug in an iPhone or pass udid".into())
}

fn key_services_summary(hs: &RsdHandshake) -> Value {
    const INTERESTING: [&str; 9] = [
        "com.apple.coredevice.displayservice",
        "com.apple.coredevice.hid.universalhidservice",
        "com.apple.coredevice.hid.indigo",
        "com.apple.coredevice.pasteboardservice",
        "com.apple.coredevice.devicecontrol",
        "com.apple.coredevice.screencaptureservice",
        "com.apple.accessibility.axAuditDaemon.remoteserver.shim.remote",
        "com.apple.security.cryptexd.remote",
        "com.apple.amfi.lockdown.shim.remote",
    ];
    let mut present = Map::new();
    for name in INTERESTING {
        present.insert(
            name.to_string(),
            json!(hs.services.get(name).map(|s| s.port)),
        );
    }
    let missing = missing_required_services(hs.services.keys().map(String::as_str));
    json!({
        "total": hs.services.len(),
        "present": present,
        "missingRequired": missing,
    })
}

fn installed_ddi_json(ddi: &InstalledDdi) -> Value {
    match ddi {
        InstalledDdi::None => Value::Null,
        InstalledDdi::Cryptex {
            identifier,
            version,
        } => json!({
            "kind": "cryptex",
            "identifier": identifier,
            "version": version,
        }),
        InstalledDdi::LegacyImageMounter { label } => json!({
            "kind": "legacy_image_mounter",
            "label": label,
        }),
    }
}

async fn op_status(args: &Map<String, Value>) -> Result<Value, String> {
    let t0 = Instant::now();
    let udid = resolve_udid(args).await?;
    let mut tunnel = session::open_tunnel(&udid)
        .await
        .map_err(ddi::DdiOpError::into_message)?;

    let dev_mode = match pair::check_developer_mode_with_provider(&tunnel.provider).await {
        pair::DevModeStatus::Enabled => json!(true),
        pair::DevModeStatus::Disabled => json!(false),
        pair::DevModeStatus::Locked => json!("locked"),
        pair::DevModeStatus::NotConnected(m) => json!(format!("not_connected: {m}")),
        pair::DevModeStatus::Failed(m) => json!(format!("error: {m}")),
    };

    let installed = match ddi::inspect_installed_ddi(
        &tunnel.provider,
        &mut tunnel.handle,
        &mut tunnel.handshake,
    )
    .await
    {
        Ok(d) => installed_ddi_json(&d),
        Err(e) => json!({ "error": e.into_message() }),
    };

    let rsd = key_services_summary(&tunnel.handshake);
    tunnel.close().await;

    let session_state = session::get(&udid).map(|h| h.debug_state());

    Ok(json!({
        "op": "status",
        "udid": udid,
        "elapsedMs": t0.elapsed().as_millis(),
        "developerMode": dev_mode,
        "installedDdi": installed,
        "rsd": rsd,
        "session": session_state,
    }))
}

async fn op_mount(args: &Map<String, Value>) -> Result<Value, String> {
    let t0 = Instant::now();
    let udid = resolve_udid(args).await?;
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let explicit_dir = args
        .get("ddiDir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let mut tunnel = session::open_tunnel(&udid)
        .await
        .map_err(ddi::DdiOpError::into_message)?;

    let stages = Arc::new(Mutex::new(Vec::<String>::new()));
    let stages_cb = stages.clone();
    let on_stage: Arc<dyn Fn(agent_screen_model::ios_coredevice::CdStage) + Send + Sync> =
        Arc::new(move |stage| {
            stages_cb
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(stage.as_str().to_string());
        });

    let report = match ddi::ensure_ddi_mounted(
        &udid,
        &tunnel.provider,
        &mut tunnel.handle,
        &mut tunnel.handshake,
        explicit_dir.as_deref(),
        force,
        on_stage,
    )
    .await
    {
        Ok(r) => r,
        Err(err) => {
            tunnel.close().await;
            return Err(err.into_message());
        }
    };

    // Phase 1 Fact #3: always open a fresh tunnel (`mss=1440`) after installing a DDI.
    if report.installed_fresh {
        tunnel.close().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        tunnel = session::open_tunnel(&udid)
            .await
            .map_err(ddi::DdiOpError::into_message)?;
    }

    let rsd = key_services_summary(&tunnel.handshake);
    tunnel.close().await;

    let stage_log = stages.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(json!({
        "op": "mount",
        "udid": udid,
        "elapsedMs": t0.elapsed().as_millis(),
        "beforeDdi": installed_ddi_json(&report.before),
        "replacedOld": report.replaced_old,
        "installedFresh": report.installed_fresh,
        "installedVersion": report.installed_version,
        "source": report.source.map(|s| s.as_str().to_string()),
        "ddiDir": report.ddi_dir.map(|p| p.display().to_string()),
        "installMs": report.install_ms,
        "stages": stage_log,
        "rsd": rsd,
    }))
}

struct GateFrameRecord {
    t_secs: f64,
    width: u32,
    height: u32,
    iosurface: bool,
    strip_hash: u64,
}

async fn op_gate(args: &Map<String, Value>) -> Result<Value, String> {
    let t_run = Instant::now();
    let rss_start = current_rss_bytes();
    let cpu_start = current_cpu_time_secs();

    let udid = resolve_udid(args).await?;
    let seconds = args
        .get("seconds")
        .and_then(Value::as_u64)
        .unwrap_or(GATE_DEFAULT_SECONDS)
        .clamp(GATE_MIN_SECONDS, GATE_MAX_SECONDS);
    let no_swipe = args
        .get("noSwipe")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_dir = args
        .get("ddiDir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    // Pause any existing session on this UDID so the gate has exclusive displayservice ownership.
    let _stopped_prev = session::stop(&udid).await;

    let mut tunnel = session::open_tunnel(&udid)
        .await
        .map_err(ddi::DdiOpError::into_message)?;

    let noop_stage: Arc<dyn Fn(agent_screen_model::ios_coredevice::CdStage) + Send + Sync> =
        Arc::new(|_| {});
    let report = match ddi::ensure_ddi_mounted(
        &udid,
        &tunnel.provider,
        &mut tunnel.handle,
        &mut tunnel.handshake,
        explicit_dir.as_deref(),
        false,
        noop_stage,
    )
    .await
    {
        Ok(r) => r,
        Err(err) => {
            tunnel.close().await;
            return Err(err.into_message());
        }
    };

    if report.installed_fresh {
        tunnel.close().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        tunnel = session::open_tunnel(&udid)
            .await
            .map_err(ddi::DdiOpError::into_message)?;
    }

    let missing = missing_required_services(tunnel.handshake.services.keys().map(String::as_str));
    if !missing.is_empty() {
        tunnel.close().await;
        return Err(format!(
            "missing required CoreDevice services after mount: {}",
            missing.join(", ")
        ));
    }

    let frames: Arc<Mutex<Vec<GateFrameRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stream_t0_cell: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let frames_cb = frames.clone();
    let t0_cb = stream_t0_cell.clone();

    let cb: video::FrameCallback = Arc::new(move |pb| {
        let now = Instant::now();
        let (strip_hash, _luma_sum, width, height, iosurface) =
            video::center_strip_hash_and_luma(&pb);
        let base = t0_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or(now);
        let t_secs = now.saturating_duration_since(base).as_secs_f64();
        frames_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(GateFrameRecord {
                t_secs,
                width,
                height,
                iosurface,
                strip_hash,
            });
    });

    let stream = match video::CdVideoStream::start(
        &udid,
        &mut tunnel.handle,
        &mut tunnel.handshake,
        &tunnel.host_ip,
        &tunnel.peer_ip,
        Some(cb),
    )
    .await
    {
        Ok(s) => s,
        Err(err) => {
            tunnel.close().await;
            return Err(err);
        }
    };

    let t_start = stream.started_at();
    *stream_t0_cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(t_start);

    let mut hid =
        match input::CdInput::connect(&udid, &mut tunnel.handle, &mut tunnel.handshake).await {
            Ok(h) => h,
            Err(err) => {
                stream.stop().await;
                tunnel.close().await;
                return Err(err);
            }
        };

    let hid_surfaces = hid.connected_surface_count().await.unwrap_or(0);
    let mut hid_send_ms = Vec::<f64>::new();
    let mut swipe_windows = Vec::<(f64, f64)>::new();
    let mut input_to_frame_ms = Vec::<f64>::new();

    let loop_res: Result<(), String> = if no_swipe {
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut err_out = Ok(());
        while Instant::now() < end {
            match hid.send_empty_multitouch().await {
                Ok(ms) => hid_send_ms.push(ms),
                Err(e) => {
                    err_out = Err(e);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        err_out
    } else {
        // Fable §2a: every 2 s, one 500 ms horizontal drag of 30 samples alternating direction.
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut dir_left = true;
        let mut err_out = Ok(());
        'swipes: while Instant::now() + Duration::from_millis(600) < end {
            let base_hash = frames
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last()
                .map(|f| f.strip_hash);
            let (x0, x1) = if dir_left {
                (52_000u16, 13_000u16)
            } else {
                (13_000u16, 52_000u16)
            };
            let y = 32_768u16;
            let w_start = t_start.elapsed().as_secs_f64();
            let mut first_move_t: Option<f64> = None;

            let steps = 30usize;
            for i in 0..=steps {
                let frac = i as f64 / steps as f64;
                let x = (f64::from(x0) + (f64::from(x1) - f64::from(x0)) * frac).round() as u16;
                match hid.send_raw_touch(TOUCHSCREEN_STATE_CONTACT, x, y).await {
                    Ok(ms) => hid_send_ms.push(ms),
                    Err(e) => {
                        err_out = Err(e);
                        break 'swipes;
                    }
                }
                if i == 1 {
                    first_move_t = Some(t_start.elapsed().as_secs_f64());
                }
                tokio::time::sleep(Duration::from_millis(16)).await;
            }
            match hid.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, x1, y).await {
                Ok(ms) => hid_send_ms.push(ms),
                Err(e) => {
                    err_out = Err(e);
                    break 'swipes;
                }
            }
            let w_end = t_start.elapsed().as_secs_f64() + 0.35;
            swipe_windows.push((w_start, w_end));

            tokio::time::sleep(Duration::from_millis(1450)).await;

            if let (Some(bh), Some(fmt)) = (base_hash, first_move_t) {
                let guard = frames.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(changed) = guard.iter().find(|f| f.t_secs >= fmt && f.strip_hash != bh)
                {
                    input_to_frame_ms.push((changed.t_secs - fmt) * 1000.0);
                }
            }
            dir_left = !dir_left;
        }
        err_out
    };

    let stats = stream.stats().clone();
    let negotiation = stream.negotiation().clone();
    let dims_cur = stats.dims().unwrap_or((1179, 2556));
    hid.shutdown(dims_cur).await;
    stream.stop().await;
    tunnel.close().await;

    loop_res?;

    let rss_end = current_rss_bytes();
    let cpu_end = current_cpu_time_secs();
    let wall_secs = t_run.elapsed().as_secs_f64();
    let cpu_pct = ((cpu_end - cpu_start) / wall_secs.max(0.001)) * 100.0;
    let rss_growth_mb = rss_end.saturating_sub(rss_start) as f64 / (1024.0 * 1024.0);

    let all_frames = frames.lock().unwrap_or_else(|e| e.into_inner());
    let first_frame_ms = stats.first_frame_ms();
    let dims = all_frames
        .last()
        .map(|f| json!([f.width, f.height, f.iosurface]));

    let mut bucket_fps = Vec::<f64>::new();
    let mut max_gap_ms = 0.0f64;
    if no_swipe {
        for sec in 1..seconds {
            let s0 = sec as f64;
            let s1 = (sec + 1) as f64;
            let cnt = all_frames
                .iter()
                .filter(|f| f.t_secs >= s0 && f.t_secs < s1)
                .count();
            bucket_fps.push(cnt as f64);
        }
        for pair in all_frames.windows(2) {
            let gap = (pair[1].t_secs - pair[0].t_secs) * 1000.0;
            if gap > max_gap_ms {
                max_gap_ms = gap;
            }
        }
    } else {
        for &(w0, w1) in &swipe_windows {
            let in_win: Vec<f64> = all_frames
                .iter()
                .filter(|f| f.t_secs >= w0 && f.t_secs <= w1)
                .map(|f| f.t_secs)
                .collect();
            let dur = (w1 - w0).max(0.1);
            bucket_fps.push(in_win.len() as f64 / dur);
            for pair in in_win.windows(2) {
                let gap = (pair[1] - pair[0]) * 1000.0;
                if gap > max_gap_ms {
                    max_gap_ms = gap;
                }
            }
        }
    }

    let decoded_ok = stats
        .frames_decoded
        .load(std::sync::atomic::Ordering::Relaxed);
    let decode_errors = stats
        .decode_errors
        .load(std::sync::atomic::Ordering::Relaxed);
    let keyframe_requests = stats
        .keyframe_requests
        .load(std::sync::atomic::Ordering::Relaxed);
    let fps_median = percentile(&bucket_fps, 0.5);
    let fps_min = bucket_fps.iter().copied().fold(f64::INFINITY, f64::min);
    let fps_min_val = if fps_min.is_finite() { fps_min } else { 0.0 };
    let fps_max = bucket_fps.iter().copied().fold(0.0f64, f64::max);
    let hid_send_p50_ms = percentile(&hid_send_ms, 0.5);
    let hid_send_p95_ms = percentile(&hid_send_ms, 0.95);
    let hid_send_max_ms = hid_send_ms.iter().copied().fold(0.0f64, f64::max);
    let input_to_frame_p50_ms = percentile(&input_to_frame_ms, 0.5);
    let input_to_frame_p95_ms = percentile(&input_to_frame_ms, 0.95);

    let pass_first_frame = first_frame_ms.is_some_and(|ms| ms <= 1500.0);
    let pass_fps = no_swipe || (fps_median >= 55.0 && fps_min_val >= 45.0);
    let pass_gap = max_gap_ms <= 500.0;
    let pass_decode_errors = decode_errors == 0 && decoded_ok > 0;
    let pass_keyframes = keyframe_requests <= 1;
    let pass_hid = hid_send_p95_ms <= 5.0;
    let pass_rss = rss_growth_mb < 30.0;
    let pass_cpu = cpu_pct < 35.0;
    let passed = pass_first_frame
        && pass_fps
        && pass_gap
        && pass_decode_errors
        && pass_keyframes
        && pass_hid
        && pass_rss
        && pass_cpu;

    Ok(json!({
        "op": "gate",
        "udid": udid,
        "seconds": seconds,
        "no_swipe": no_swipe,
        "audio_meta": { "keys": negotiation.audio_keys },
        "video_meta": {
            "keys": negotiation.video_keys,
            "stream_groups": negotiation.video_stream_groups,
        },
        "hid_surfaces": hid_surfaces,
        "rtp_packets": stats.rtp_packets.load(std::sync::atomic::Ordering::Relaxed),
        "rtcp_in": stats.rtcp_in.load(std::sync::atomic::Ordering::Relaxed),
        "rctl_sent": stats.rctl_sent.load(std::sync::atomic::Ordering::Relaxed),
        "frame_acks_sent": stats.frame_acks_sent.load(std::sync::atomic::Ordering::Relaxed),
        "decoded_ok": decoded_ok,
        "decode_errors": decode_errors,
        "keyframe_requests": keyframe_requests,
        "first_frame_ms": first_frame_ms,
        "dims": dims,
        "swipe_windows": swipe_windows.len(),
        "fps_median": fps_median,
        "fps_min": fps_min_val,
        "fps_max": fps_max,
        "max_gap_ms": max_gap_ms,
        "hid_send_count": hid_send_ms.len(),
        "hid_send_p50_ms": hid_send_p50_ms,
        "hid_send_p95_ms": hid_send_p95_ms,
        "hid_send_max_ms": hid_send_max_ms,
        "input_to_frame_samples": input_to_frame_ms.len(),
        "input_to_frame_p50_ms": input_to_frame_p50_ms,
        "input_to_frame_p95_ms": input_to_frame_p95_ms,
        "rss_start_mb": rss_start as f64 / (1024.0 * 1024.0),
        "rss_end_mb": rss_end as f64 / (1024.0 * 1024.0),
        "rss_growth_mb": rss_growth_mb,
        "cpu_pct_one_core": cpu_pct,
        "passed": passed,
    }))
}

async fn op_screenshot(args: &Map<String, Value>) -> Result<Value, String> {
    let t0 = Instant::now();
    let udid = resolve_udid(args).await?;
    let out_path = args
        .get("out")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let png = if let Some(existing) = session::get(&udid) {
        existing.capture_png().await?
    } else {
        let mut tunnel = session::open_tunnel(&udid)
            .await
            .map_err(ddi::DdiOpError::into_message)?;
        let res = input::take_screenshot(&mut tunnel.handle, &mut tunnel.handshake).await;
        tunnel.close().await;
        res?
    };

    if let Some(ref path) = out_path {
        std::fs::write(path, &png)
            .map_err(|e| format!("failed to write screenshot {}: {e}", path.display()))?;
    }

    Ok(json!({
        "op": "screenshot",
        "udid": udid,
        "bytes": png.len(),
        "out": out_path.map(|p| p.display().to_string()),
        "elapsedMs": t0.elapsed().as_millis(),
    }))
}

async fn op_stop(args: &Map<String, Value>) -> Result<Value, String> {
    if let Some(udid) = args
        .get("udid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let stopped = session::stop(udid).await;
        Ok(json!({
            "op": "stop",
            "udid": udid,
            "stopped": stopped,
        }))
    } else {
        let stopped = session::stop_all().await;
        Ok(json!({
            "op": "stop",
            "stopped": stopped,
        }))
    }
}

fn op_debug() -> Value {
    let local_xcode = ddi::detect_local_xcode_ddi().map(|(b, p)| {
        json!({
            "build": b.to_string(),
            "path": p.display().to_string(),
        })
    });
    let proxy = ddi::detect_system_proxy().map(|p| p.curl_arg());
    json!({
        "op": "debug",
        "sessions": session::debug_all(),
        "cacheDir": ddi::ddi_cache_dir().display().to_string(),
        "localXcodeDdi": local_xcode,
        "systemProxy": proxy,
    })
}

fn percentile(vals: &[f64], p: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn current_rss_bytes() -> u64 {
    unsafe {
        let mut info: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut info) == 0 {
            return info.ru_maxrss as u64;
        }
    }
    0
}

fn current_cpu_time_secs() -> f64 {
    unsafe {
        let mut info: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut info) == 0 {
            let u = info.ru_utime.tv_sec as f64 + info.ru_utime.tv_usec as f64 / 1e6;
            let s = info.ru_stime.tv_sec as f64 + info.ru_stime.tv_usec as f64 / 1e6;
            return u + s;
        }
    }
    0.0
}
