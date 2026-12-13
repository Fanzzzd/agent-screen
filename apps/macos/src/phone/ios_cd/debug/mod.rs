//! `debugIosCd`: the `e2e`-only hook that drives the `CoreDevice` engine in
//! isolation (status, DDI mount, the stream/HID gate, screenshots, stop).

mod gate;

use super::ddi::{self, DdiOpError, MountReport};
use super::session::{self, TunnelConn};
use super::{input, pair};
use agent_screen_model::ios_coredevice::{CdStage, InstalledDdi, missing_required_services};
use idevice::services::rsd::RsdHandshake;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// `e2e`-only debug hook for exercising the `CoreDevice` engine in isolation
/// during Phase 2 Track E and Phase 4 clean-customer gates.
///
/// Supported ops: `"status"`, `"mount"`, `"gate"`, `"screenshot"`, `"stop"`, `"debug"`.
pub(crate) fn debug_handle(op: &str, args: &Map<String, Value>) -> Result<Value, String> {
    if op == "debug" {
        return Ok(op_debug());
    }
    let op_owned = op.to_string();
    let args_owned = args.clone();
    // GPUI background executor uses macOS GCD threads (512 KB stack); run large
    // CoreDevice futures on an 8 MB thread so unoptimized debug builds never overflow.
    std::thread::Builder::new()
        .name(format!("ios-cd-dbg-{op_owned}"))
        .stack_size(8 * 1024 * 1024)
        .spawn(move || match op_owned.as_str() {
            "status" => session::rt().block_on(Box::pin(op_status(&args_owned))),
            "mount" => session::rt().block_on(Box::pin(op_mount(&args_owned))),
            "gate" => session::rt().block_on(Box::pin(gate::op_gate(&args_owned))),
            "screenshot" => session::rt().block_on(Box::pin(op_screenshot(&args_owned))),
            "stop" => session::rt().block_on(Box::pin(op_stop(&args_owned))),
            other => Err(format!(
                "unknown debugIosCd op '{other}' (expected status, mount, gate, screenshot, stop, or debug)"
            )),
        })
        .map_err(|e| format!("failed to spawn debugIosCd worker thread: {e}"))?
        .join()
        .map_err(|_| "debugIosCd worker thread panicked".to_string())?
}

/// The `udid` argument, else the first iPhone usbmuxd lists.
async fn resolve_udid(args: &Map<String, Value>) -> Result<String, String> {
    if let Some(udid) = arg_udid(args) {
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

fn arg_udid(args: &Map<String, Value>) -> Option<&str> {
    args.get("udid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn arg_ddi_dir(args: &Map<String, Value>) -> Option<PathBuf> {
    args.get("ddiDir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

async fn open(udid: &str) -> Result<TunnelConn, String> {
    Box::pin(session::open_tunnel(udid))
        .await
        .map_err(DdiOpError::into_message)
}

/// Open a tunnel and make sure the DDI is mounted, reopening the tunnel
/// after a fresh install (Phase 1 Fact #3: always open a fresh tunnel
/// (`mss=1440`) after installing a DDI).
async fn open_mounted(
    udid: &str,
    explicit_dir: Option<&Path>,
    force: bool,
    on_stage: Arc<dyn Fn(CdStage) + Send + Sync>,
) -> Result<(TunnelConn, MountReport), String> {
    let mut tunnel = open(udid).await?;
    let report = match Box::pin(ddi::ensure_ddi_mounted(
        udid,
        &tunnel.provider,
        &mut tunnel.handle,
        &mut tunnel.handshake,
        explicit_dir,
        force,
        on_stage,
    ))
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
        tunnel = open(udid).await?;
    }
    Ok((tunnel, report))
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
    let present: Map<String, Value> = INTERESTING
        .into_iter()
        .map(|name| {
            (
                name.to_string(),
                json!(hs.services.get(name).map(|s| s.port)),
            )
        })
        .collect();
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
    let mut tunnel = open(&udid).await?;

    let dev_mode = match pair::check_developer_mode_with_provider(&tunnel.provider).await {
        pair::DevModeStatus::Enabled => json!(true),
        pair::DevModeStatus::Disabled => json!(false),
        pair::DevModeStatus::Locked => json!("locked"),
        pair::DevModeStatus::NotConnected(m) => json!(format!("not_connected: {m}")),
        pair::DevModeStatus::Failed(m) => json!(format!("error: {m}")),
    };

    let installed = match Box::pin(ddi::inspect_installed_ddi(
        &tunnel.provider,
        &mut tunnel.handle,
        &mut tunnel.handshake,
    ))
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
    let explicit_dir = arg_ddi_dir(args);

    if force {
        // Stop any live session holding /System/Developer services before replacing the DDI.
        let _stopped = session::stop(&udid).await;
    }

    let stages = Arc::new(Mutex::new(Vec::<String>::new()));
    let stages_cb = stages.clone();
    let on_stage: Arc<dyn Fn(CdStage) + Send + Sync> = Arc::new(move |stage| {
        stages_cb
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(stage.as_str().to_string());
    });

    let (tunnel, report) = Box::pin(open_mounted(
        &udid,
        explicit_dir.as_deref(),
        force,
        on_stage,
    ))
    .await?;
    let rsd = key_services_summary(&tunnel.handshake);
    tunnel.close().await;

    let stage_log = stages
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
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
        let mut tunnel = open(&udid).await?;
        let res = Box::pin(input::take_screenshot(
            &mut tunnel.handle,
            &mut tunnel.handshake,
        ))
        .await;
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
    if let Some(udid) = arg_udid(args) {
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
