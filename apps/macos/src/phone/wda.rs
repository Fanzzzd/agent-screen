//! Built-in WebDriverAgent (WDA) lifecycle manager for physical USB iPhones.
//!
//! Eliminates manual git-cloning, Xcode project configuration, and terminal
//! `xcodebuild` commands: detects Xcode + signing identities in Keychain,
//! downloads a pinned SHA-256-verified Appium WebDriverAgent source tarball on
//! first setup, builds/signs with `-allowProvisioningUpdates`, launches
//! `xcodebuild test-without-building`, auto-rebuilds on 7-day free-account
//! profile expiry, and reports structured `WdaFailure` guidance to the UI.

use super::exec;
use super::ios_usb::{self, ManagedIdeviceWdaStart, WdaTarget};
use super::runtime;
use super::xcode;
use agent_screen_model::wda::{
    WdaFailure, WdaPhase, classify_xcodebuild_error, parse_signing_identities, select_xctestrun,
    wda_bundle_id,
};
use std::collections::HashMap;
use std::future::Future;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WDA_VERSION: &str = "16.15.3";
const WDA_TARBALL_URL: &str =
    "https://github.com/appium/WebDriverAgent/archive/refs/tags/v16.15.3.tar.gz";
const WDA_TARBALL_SHA256: &str = "a232b9faaa47e33d5348dea362910a772ebf6f3b405d2a680ba9d488e30266e5";

const BUILD_TIMEOUT: Duration = Duration::from_secs(300);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(90);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const IDEVICE_READINESS_TIMEOUT: Duration = Duration::from_secs(45);
const ENV_CACHE_TTL: Duration = Duration::from_secs(10);

/// Host Mac readiness for building and launching WebDriverAgent over USB.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WdaEnvironment {
    pub has_xcode: bool,
    pub team_id: Option<String>,
    pub has_xctestrun: bool,
}

enum ActiveRunner {
    Idevice {
        cancel: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        abort: Option<tokio::task::AbortHandle>,
    },
    Xcode(Arc<Mutex<Option<Child>>>),
}

impl ActiveRunner {
    fn stop(self) {
        match self {
            Self::Idevice { cancel, abort } => {
                if let Some(handle) = abort {
                    handle.abort();
                }
                let mut guard = cancel.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(tx) = guard.take()
                    && tx.send(()).is_err()
                {
                    log::debug!("wda: idevice watcher already exited before stop signal");
                }
            }
            Self::Xcode(slot) => {
                kill_slot(&slot);
            }
        }
    }
}

struct DeviceRunner {
    phase: WdaPhase,
    active: Option<ActiveRunner>,
    generation: u64,
}

impl Default for DeviceRunner {
    fn default() -> Self {
        Self {
            phase: WdaPhase::Idle,
            active: None,
            generation: 0,
        }
    }
}

#[derive(Default)]
struct WdaManager {
    runners: HashMap<String, DeviceRunner>,
    env_cache: Option<(Instant, WdaEnvironment)>,
}

fn manager() -> &'static Mutex<WdaManager> {
    static MANAGER: OnceLock<Mutex<WdaManager>> = OnceLock::new();
    MANAGER.get_or_init(|| Mutex::new(WdaManager::default()))
}

/// Return cached host WDA environment (never blocks UI render threads).
pub fn cached_environment() -> WdaEnvironment {
    if xcode::no_xcode_override() {
        return WdaEnvironment {
            has_xcode: false,
            team_id: std::env::var("AGENTSCREEN_WDA_TEAM")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            has_xctestrun: find_xctestrun().is_some(),
        };
    }
    let g = manager().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, env)) = &g.env_cache {
        return env.clone();
    }
    drop(g);
    // Cheap filesystem-only initial estimate until background probe fills cache.
    WdaEnvironment {
        has_xcode: xcode::cached_has_xcode(),
        team_id: std::env::var("AGENTSCREEN_WDA_TEAM")
            .ok()
            .filter(|s| !s.trim().is_empty()),
        has_xctestrun: find_xctestrun().is_some(),
    }
}

/// Probe Xcode, Keychain signing identities, and existing `.xctestrun` off the
/// main thread and cache the result for [`ENV_CACHE_TTL`].
pub fn probe_environment(force: bool) -> WdaEnvironment {
    if !force && !xcode::no_xcode_override() {
        let g = manager().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, env)) = &g.env_cache
            && at.elapsed() < ENV_CACHE_TTL
        {
            return env.clone();
        }
    }
    let has_xcode = detect_xcode();
    let team_id = if has_xcode {
        detect_team_id()
    } else {
        std::env::var("AGENTSCREEN_WDA_TEAM")
            .ok()
            .filter(|s| !s.trim().is_empty())
    };
    let env = WdaEnvironment {
        has_xcode,
        team_id,
        has_xctestrun: find_xctestrun().is_some(),
    };
    manager()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .env_cache = Some((Instant::now(), env.clone()));
    env
}

/// Current setup/run phase of Agent Screen's built-in WDA runner for `udid`.
pub fn phase(udid: &str) -> WdaPhase {
    manager()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runners
        .get(udid)
        .map(|r| r.phase.clone())
        .unwrap_or(WdaPhase::Idle)
}

/// Diagnostics snapshot for `debugPhones`.
pub fn debug_state() -> serde_json::Value {
    let g = manager().lock().unwrap_or_else(|e| e.into_inner());
    let runners: serde_json::Map<String, serde_json::Value> = g
        .runners
        .iter()
        .map(|(udid, r)| {
            let detail = match &r.phase {
                WdaPhase::Failed(f) => serde_json::json!({
                    "phase": r.phase.as_str(),
                    "error": f.summary_en(),
                }),
                _ => serde_json::json!({ "phase": r.phase.as_str() }),
            };
            (udid.clone(), detail)
        })
        .collect();
    let env = g
        .env_cache
        .as_ref()
        .map(|(_, e)| e.clone())
        .unwrap_or_default();
    serde_json::json!({
        "hasXcode": env.has_xcode,
        "hasTeam": env.team_id.is_some(),
        "hasXctestrun": env.has_xctestrun,
        "runners": runners,
    })
}

fn set_phase(udid: &str, generation: u64, phase: WdaPhase, on_change: &(dyn Fn() + Send + Sync)) {
    let changed = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.runners.entry(udid.to_string()).or_default();
        if entry.generation != generation {
            return;
        }
        let changed = entry.phase != phase;
        entry.phase = phase;
        changed
    };
    if changed {
        on_change();
    }
}

fn generation_current(udid: &str, generation: u64) -> bool {
    manager()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runners
        .get(udid)
        .is_some_and(|r| r.generation == generation)
}

fn clear_active_if_current(udid: &str, generation: u64) -> bool {
    let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = g.runners.get_mut(udid) else {
        return false;
    };
    if entry.generation != generation {
        return false;
    }
    entry.active = None;
    true
}

fn attach_idevice_watcher<F>(
    udid: String,
    generation: u64,
    abort: Option<tokio::task::AbortHandle>,
    wait_fut: F,
    on_change: Arc<dyn Fn() + Send + Sync>,
    allow_xcode_rebuild: bool,
) -> bool
where
    F: Future<Output = Result<(), String>> + Send + 'static,
{
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let phase_changed = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = g.runners.get_mut(&udid) else {
            drop(g);
            if let Some(h) = abort {
                h.abort();
            }
            return false;
        };
        if entry.generation != generation {
            drop(g);
            if let Some(h) = abort {
                h.abort();
            }
            return false;
        }
        entry.active = Some(ActiveRunner::Idevice {
            cancel: Mutex::new(Some(cancel_tx)),
            abort: abort.clone(),
        });
        let changed = entry.phase != WdaPhase::Running;
        entry.phase = WdaPhase::Running;
        changed
    };
    ios_usb::invalidate_probe(&udid);
    if phase_changed {
        on_change();
    }

    runtime::rt().spawn(async move {
        let exit_res = tokio::select! {
            _ = cancel_rx => {
                if let Some(h) = abort {
                    h.abort();
                }
                return;
            }
            res = wait_fut => res,
        };
        let err_msg = match exit_res {
            Ok(()) => "WebDriverAgent runner exited unexpectedly".to_string(),
            Err(e) => e,
        };
        handle_idevice_exit(&udid, generation, &err_msg, on_change, allow_xcode_rebuild);
    });
    true
}

fn should_skip_xcode_fallback(failure: &WdaFailure) -> bool {
    matches!(
        failure,
        WdaFailure::UntrustedCert
            | WdaFailure::DeveloperModeOff
            | WdaFailure::Locked
            | WdaFailure::DeviceNotPaired
            | WdaFailure::DeviceOffline
    )
}

fn rebuild_and_launch(
    udid: &str,
    generation: u64,
    env: &WdaEnvironment,
    on_change: &(dyn Fn() + Send + Sync),
) {
    remove_stale_xctestruns();
    match ensure_built(udid, generation, env, on_change) {
        Ok(rebuilt) => {
            if let LaunchOutcome::Failed(f2) =
                launch_and_watch(udid, generation, &rebuilt, on_change)
            {
                log::warn!(
                    "wda {udid}: launch after auto-rebuild failed ({f2:?}): {}",
                    f2.summary_en()
                );
                set_phase(udid, generation, WdaPhase::Failed(f2), on_change);
            }
        }
        Err(build_fail) => {
            log::warn!(
                "wda {udid}: auto-rebuild failed ({build_fail:?}): {}",
                build_fail.summary_en()
            );
            set_phase(udid, generation, WdaPhase::Failed(build_fail), on_change);
        }
    }
}

fn handle_idevice_exit(
    udid: &str,
    generation: u64,
    err_msg: &str,
    on_change: Arc<dyn Fn() + Send + Sync>,
    allow_xcode_rebuild: bool,
) {
    if !clear_active_if_current(udid, generation) {
        return;
    }
    ios_usb::invalidate_probe(udid);
    let failure = classify_xcodebuild_error(err_msg);
    log::warn!("wda {udid}: idevice XCTest runner exited ({err_msg}) -> {failure:?}");
    if allow_xcode_rebuild && failure.should_auto_rebuild() {
        let udid_owned = udid.to_string();
        let on_change_bg = Arc::clone(&on_change);
        let failure_bg = failure.clone();
        if let Err(err) = std::thread::Builder::new()
            .name(format!("wda-rebuild-{udid_owned}"))
            .spawn(move || {
                if !generation_current(&udid_owned, generation) {
                    return;
                }
                let env = probe_environment(true);
                if !env.has_xcode {
                    log::warn!(
                        "wda {udid_owned}: signing profile expired after idevice exit, but Xcode is unavailable; cannot auto-rebuild"
                    );
                    set_phase(
                        &udid_owned,
                        generation,
                        WdaPhase::Failed(failure_bg),
                        on_change_bg.as_ref(),
                    );
                    return;
                }
                log::info!(
                    "wda {udid_owned}: signing profile expired after idevice exit, rebuilding via Xcode"
                );
                rebuild_and_launch(&udid_owned, generation, &env, on_change_bg.as_ref());
            })
        {
            log::warn!("wda {udid}: failed to spawn auto-rebuild thread: {err}");
            set_phase(
                udid,
                generation,
                WdaPhase::Failed(WdaFailure::CommandFailed(format!(
                    "failed to spawn WDA rebuild thread: {err}"
                ))),
                on_change.as_ref(),
            );
        }
        return;
    }
    set_phase(
        udid,
        generation,
        WdaPhase::Failed(failure),
        on_change.as_ref(),
    );
}

/// Start (and build/sign if needed) WebDriverAgentRunner on a WDA-routed USB
/// iPhone in a background thread. Accepting [`WdaTarget`] guarantees an iOS 27+
/// `IosCoreDevice` phone can never invoke WDA setup (ADR 0037).
pub(crate) fn start_async(target: WdaTarget, on_change: impl Fn() + Send + Sync + 'static) {
    if target.is_remote() {
        log::warn!(
            "wda: ignoring start_async for remote WDA endpoint {}",
            target.serial()
        );
        return;
    }
    let udid = target.serial().to_string();
    let (generation, prev) = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.runners.entry(udid.clone()).or_default();
        if entry.phase.is_busy() {
            return;
        }
        // Take any stale runner and stop it outside the mutex on a background thread.
        let prev = entry.active.take();
        entry.generation = entry.generation.wrapping_add(1).max(1);
        entry.phase = WdaPhase::Starting;
        (entry.generation, prev)
    };
    if let Some(prev) = prev {
        std::thread::spawn(move || prev.stop());
    }
    let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(on_change);
    on_change();

    let on_change_bg = Arc::clone(&on_change);
    if let Err(err) = std::thread::Builder::new()
        .name(format!("wda-runner-{udid}"))
        .spawn(move || {
            run_for_device(&target, generation, on_change_bg);
        })
    {
        log::warn!("wda {udid}: failed to spawn runner thread: {err}");
        set_phase(
            &udid,
            generation,
            WdaPhase::Failed(WdaFailure::CommandFailed(format!(
                "failed to spawn WDA runner thread: {err}"
            ))),
            on_change.as_ref(),
        );
    }
}

/// Stop any managed WDA runner (`idevice` XCTest or `xcodebuild`) for `udid`.
pub fn stop_for_device(udid: &str) {
    let active = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = g.runners.get_mut(udid) else {
            return;
        };
        entry.generation = entry.generation.wrapping_add(1).max(1);
        entry.phase = WdaPhase::Idle;
        entry.active.take()
    };
    if let Some(runner) = active {
        std::thread::spawn(move || runner.stop());
    }
}

/// Stop every managed WDA runner when Agent Screen quits.
pub fn shutdown_all() {
    let active: Vec<ActiveRunner> = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.runners
            .values_mut()
            .filter_map(|r| {
                r.generation = r.generation.wrapping_add(1).max(1);
                r.phase = WdaPhase::Idle;
                r.active.take()
            })
            .collect()
    };
    for runner in active {
        runner.stop();
    }
}

fn run_for_device(target: &WdaTarget, generation: u64, on_change: Arc<dyn Fn() + Send + Sync>) {
    let udid = target.serial();
    if ios_usb::probe_now(target) {
        ios_usb::invalidate_probe(udid);
        set_phase(udid, generation, WdaPhase::Running, on_change.as_ref());
        return;
    }

    // Fast pure-Rust path: if WebDriverAgentRunner is already installed on the
    // iPhone, launch it directly via `idevice`'s `XCUITestService` over RSD or
    // lockdown — zero Xcode, zero `xcodebuild`, zero sudo.
    let mut idevice_failure: Option<WdaFailure> = None;
    match ios_usb::start_installed_wda_managed(udid, IDEVICE_READINESS_TIMEOUT) {
        ManagedIdeviceWdaStart::Started(task) => {
            if !generation_current(udid, generation) {
                task.abort();
                return;
            }
            let abort = task.abort_handle();
            let wait_fut = async move {
                match task.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(e) => Err(format!("wda runner task join failed: {e}")),
                }
            };
            if attach_idevice_watcher(
                udid.to_string(),
                generation,
                Some(abort),
                wait_fut,
                on_change,
                true,
            ) {
                log::info!("wda {udid}: started installed runner directly via idevice XCTest");
            }
            return;
        }
        ManagedIdeviceWdaStart::NotInstalled => {
            log::info!("wda {udid}: no installed WDA runner found on device; trying Xcode setup");
        }
        ManagedIdeviceWdaStart::Failed(err) => {
            let classified = classify_xcodebuild_error(&err);
            if should_skip_xcode_fallback(&classified) {
                log::warn!(
                    "wda {udid}: idevice XCTest launch failed ({err} -> {classified:?}); skipping Xcode fallback"
                );
                set_phase(
                    udid,
                    generation,
                    WdaPhase::Failed(classified),
                    on_change.as_ref(),
                );
                return;
            }
            log::warn!(
                "wda {udid}: idevice XCTest launch failed ({err} -> {classified:?}); falling back to Xcode"
            );
            idevice_failure = Some(classified);
        }
    }

    if !generation_current(udid, generation) {
        return;
    }

    let env = probe_environment(true);
    if !env.has_xcode {
        let failure = idevice_failure.unwrap_or(WdaFailure::NoXcode);
        log::warn!(
            "wda {udid}: Xcode is unavailable; reporting WDA startup failure ({failure:?}): {}",
            failure.summary_en()
        );
        set_phase(
            udid,
            generation,
            WdaPhase::Failed(failure),
            on_change.as_ref(),
        );
        return;
    }
    let force_rebuild = idevice_failure
        .as_ref()
        .is_some_and(WdaFailure::should_auto_rebuild);
    let xctestrun = if force_rebuild {
        log::info!("wda {udid}: signing profile expired; rebuilding WebDriverAgent via Xcode");
        remove_stale_xctestruns();
        match ensure_built(udid, generation, &env, on_change.as_ref()) {
            Ok(path) => path,
            Err(failure) => {
                log::warn!(
                    "wda {udid}: Xcode rebuild failed ({failure:?}): {}",
                    failure.summary_en()
                );
                set_phase(
                    udid,
                    generation,
                    WdaPhase::Failed(failure),
                    on_change.as_ref(),
                );
                return;
            }
        }
    } else {
        match find_xctestrun() {
            Some(path) => path,
            None => match ensure_built(udid, generation, &env, on_change.as_ref()) {
                Ok(path) => path,
                Err(failure) => {
                    log::warn!(
                        "wda {udid}: Xcode build failed ({failure:?}): {}",
                        failure.summary_en()
                    );
                    set_phase(
                        udid,
                        generation,
                        WdaPhase::Failed(failure),
                        on_change.as_ref(),
                    );
                    return;
                }
            },
        }
    };

    if !generation_current(udid, generation) {
        return;
    }

    match launch_and_watch(udid, generation, &xctestrun, on_change.as_ref()) {
        LaunchOutcome::Stopped => {}
        LaunchOutcome::Failed(failure) if failure.should_auto_rebuild() => {
            log::info!("wda {udid}: signing profile expired, rebuilding automatically");
            let fresh_env = probe_environment(true);
            rebuild_and_launch(udid, generation, &fresh_env, on_change.as_ref());
        }
        LaunchOutcome::Failed(failure) => {
            log::warn!(
                "wda {udid}: xcodebuild launch failed ({failure:?}): {}",
                failure.summary_en()
            );
            set_phase(
                udid,
                generation,
                WdaPhase::Failed(failure),
                on_change.as_ref(),
            );
        }
    }
}

enum LaunchOutcome {
    Stopped,
    Failed(WdaFailure),
}

fn drain_pipe_lines(pipe: Box<dyn Read + Send>, logs: &Arc<Mutex<Vec<String>>>, stream: &str) {
    let mut reader = BufReader::new(pipe);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&raw);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let mut buf = logs.lock().unwrap_or_else(|e| e.into_inner());
                if buf.len() >= 160 {
                    buf.remove(0);
                }
                buf.push(trimmed.to_string());
            }
            Err(err) => {
                log::warn!("wda: error reading xcodebuild {stream} pipe: {err}");
                break;
            }
        }
    }
}

fn launch_and_watch(
    udid: &str,
    generation: u64,
    xctestrun: &Path,
    on_change: &(dyn Fn() + Send + Sync),
) -> LaunchOutcome {
    set_phase(udid, generation, WdaPhase::Starting, on_change);
    log::info!(
        "wda {udid}: starting xcodebuild test-without-building ({})",
        xctestrun.display()
    );
    let dest = format!("id={udid}");
    let xctestrun_arg = xctestrun.to_string_lossy().into_owned();
    let launch_args = [
        "test-without-building",
        "-xctestrun",
        &xctestrun_arg,
        "-destination",
        &dest,
    ];
    exec::log_spawn(Path::new("/usr/bin/xcodebuild"), &launch_args);
    let mut child = match Command::new("/usr/bin/xcodebuild")
        .args(launch_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return LaunchOutcome::Failed(WdaFailure::CommandFailed(format!(
                "failed to launch xcodebuild: {e}"
            )));
        }
    };

    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    for (stream_name, pipe) in [
        (
            "stdout",
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ),
        (
            "stderr",
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ),
    ] {
        let Some(pipe) = pipe else {
            continue;
        };
        let logs = logs.clone();
        if let Err(err) = std::thread::Builder::new()
            .name(format!("wda-xcodebuild-{stream_name}"))
            .spawn(move || drain_pipe_lines(pipe, &logs, stream_name))
        {
            log::warn!("wda {udid}: failed to spawn xcodebuild {stream_name} reader thread: {err}");
        }
    }

    let child_slot = Arc::new(Mutex::new(Some(child)));
    {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = g.runners.get_mut(udid) else {
            drop(g);
            kill_slot(&child_slot);
            return LaunchOutcome::Stopped;
        };
        if entry.generation != generation {
            drop(g);
            kill_slot(&child_slot);
            return LaunchOutcome::Stopped;
        }
        entry.active = Some(ActiveRunner::Xcode(child_slot.clone()));
    }

    let mut announced_running = false;
    let started = Instant::now();
    loop {
        if !generation_current(udid, generation) {
            kill_slot(&child_slot);
            return LaunchOutcome::Stopped;
        }
        let exited = {
            let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(c) => match c.try_wait() {
                    Ok(status) => Ok(status),
                    Err(err) => Err(err),
                },
                None => return LaunchOutcome::Stopped,
            }
        };
        let exited = match exited {
            Ok(status) => status,
            Err(err) => {
                log::warn!("wda {udid}: failed to poll xcodebuild process state: {err}");
                kill_slot(&child_slot);
                if !clear_active_if_current(udid, generation) {
                    return LaunchOutcome::Stopped;
                }
                ios_usb::invalidate_probe(udid);
                return LaunchOutcome::Failed(WdaFailure::CommandFailed(format!(
                    "failed to monitor xcodebuild process: {err}"
                )));
            }
        };
        if let Some(status) = exited {
            if !clear_active_if_current(udid, generation) {
                return LaunchOutcome::Stopped;
            }
            ios_usb::invalidate_probe(udid);
            // Brief settle for log reader threads to flush the last error lines.
            std::thread::sleep(Duration::from_millis(120));
            let combined = logs.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
            let classified = classify_xcodebuild_error(&combined);
            log::warn!(
                "wda {udid}: xcodebuild exited ({status}) -> {classified:?}: {}",
                classified.summary_en()
            );
            return LaunchOutcome::Failed(classified);
        }

        let usb_target = WdaTarget::usb_wda(udid);
        if !announced_running && ios_usb::probe_now(&usb_target) {
            announced_running = true;
            log::info!(
                "wda {udid}: WebDriverAgent answering in {} ms",
                started.elapsed().as_millis()
            );
            ios_usb::invalidate_probe(udid);
            set_phase(udid, generation, WdaPhase::Running, on_change);
        } else if !announced_running && started.elapsed() >= STARTUP_TIMEOUT {
            kill_slot(&child_slot);
            if !clear_active_if_current(udid, generation) {
                return LaunchOutcome::Stopped;
            }
            ios_usb::invalidate_probe(udid);
            let combined = logs.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
            let classified = classify_xcodebuild_error(&combined);
            log::warn!(
                "wda {udid}: xcodebuild did not start WebDriverAgent within {}s ({classified:?})",
                STARTUP_TIMEOUT.as_secs()
            );
            return match classified {
                WdaFailure::CommandFailed(detail) => {
                    let msg = if combined.trim().is_empty() {
                        format!(
                            "WebDriverAgent did not respond within {}s",
                            STARTUP_TIMEOUT.as_secs()
                        )
                    } else {
                        format!(
                            "WebDriverAgent did not respond within {}s ({detail})",
                            STARTUP_TIMEOUT.as_secs()
                        )
                    };
                    LaunchOutcome::Failed(WdaFailure::CommandFailed(msg))
                }
                specific => LaunchOutcome::Failed(specific),
            };
        }

        let sleep_ms = if announced_running { 1500 } else { 350 };
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }
}

fn kill_slot(slot: &Arc<Mutex<Option<Child>>>) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut child) = guard.take() {
        let pid = child.id();
        if let Err(err) = child.kill()
            && err.kind() != std::io::ErrorKind::InvalidInput
        {
            log::warn!("wda: failed to kill xcodebuild child (pid {pid}): {err}");
        }
        if let Err(err) = child.wait() {
            log::warn!("wda: failed to reap xcodebuild child (pid {pid}): {err}");
        }
    }
}

fn ensure_built(
    udid: &str,
    generation: u64,
    env: &WdaEnvironment,
    on_change: &(dyn Fn() + Send + Sync),
) -> Result<PathBuf, WdaFailure> {
    let Some(team_id) = env.team_id.as_deref() else {
        return Err(WdaFailure::NoSigningTeam);
    };
    let src_dir = match find_wda_source() {
        Some(dir) => dir,
        None => {
            set_phase(udid, generation, WdaPhase::Downloading, on_change);
            download_wda_source()?
        }
    };
    if !generation_current(udid, generation) {
        return Err(WdaFailure::CommandFailed("cancelled".into()));
    }

    set_phase(udid, generation, WdaPhase::Building, on_change);
    let dd = derived_data_dir().ok_or_else(|| {
        WdaFailure::CommandFailed("HOME is unset; cannot locate Application Support".into())
    })?;
    std::fs::create_dir_all(&dd).map_err(|e| {
        WdaFailure::CommandFailed(format!(
            "failed to create DerivedData directory {}: {e}",
            dd.display()
        ))
    })?;

    let bundle_id = std::env::var("AGENTSCREEN_WDA_BUNDLE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| wda_bundle_id(team_id));
    let proj = src_dir.join("WebDriverAgent.xcodeproj");
    log::info!("wda {udid}: building WebDriverAgentRunner (team={team_id}, bundle={bundle_id})");
    let args = [
        "build-for-testing".to_string(),
        "-project".into(),
        proj.to_string_lossy().into_owned(),
        "-scheme".into(),
        "WebDriverAgentRunner".into(),
        "-destination".into(),
        format!("id={udid}"),
        "-derivedDataPath".into(),
        dd.to_string_lossy().into_owned(),
        "-allowProvisioningUpdates".into(),
        format!("DEVELOPMENT_TEAM={team_id}"),
        "CODE_SIGN_STYLE=Automatic".into(),
        format!("PRODUCT_BUNDLE_IDENTIFIER={bundle_id}"),
    ];
    let out = super::run_cmd_with_timeout(Path::new("/usr/bin/xcodebuild"), &args, BUILD_TIMEOUT)
        .map_err(WdaFailure::CommandFailed)?;
    if !out.status.success() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let failure = classify_xcodebuild_error(&combined);
        log::warn!(
            "wda {udid}: xcodebuild build-for-testing failed ({}) -> {failure:?}",
            out.status
        );
        return Err(failure);
    }
    probe_environment(true);
    find_xctestrun().ok_or_else(|| {
        WdaFailure::CommandFailed("xcodebuild finished without producing an .xctestrun file".into())
    })
}

fn wda_root_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/Agent Screen/wda"))
}

fn derived_data_dir() -> Option<PathBuf> {
    Some(wda_root_dir()?.join("dd"))
}

fn remove_file_if_exists(path: &Path, label: &str) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("wda: failed to remove {label} {}: {err}", path.display());
    }
}

fn remove_dir_if_exists(path: &Path, label: &str) {
    if let Err(err) = std::fs::remove_dir_all(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("wda: failed to remove {label} {}: {err}", path.display());
    }
}

fn find_xctestrun() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AGENTSCREEN_WDA_XCTESTRUN")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        if p.is_file() {
            return Some(p);
        }
        log::warn!(
            "wda: AGENTSCREEN_WDA_XCTESTRUN points to missing file {}; ignoring override",
            p.display()
        );
    }
    let products = derived_data_dir()?.join("Build/Products");
    let rd = match std::fs::read_dir(&products) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            log::warn!(
                "wda: failed to scan DerivedData products {}: {err}",
                products.display()
            );
            return None;
        }
    };
    let mut names = Vec::new();
    for entry in rd {
        match entry {
            Ok(e) => {
                if let Ok(name) = e.file_name().into_string() {
                    names.push(name);
                }
            }
            Err(err) => {
                log::warn!("wda: failed to read entry in {}: {err}", products.display());
            }
        }
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    select_xctestrun(&refs).map(|picked| products.join(picked))
}

fn remove_stale_xctestruns() {
    let Some(dd) = derived_data_dir() else {
        return;
    };
    let products = dd.join("Build/Products");
    let rd = match std::fs::read_dir(&products) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            log::warn!(
                "wda: failed to scan {} while cleaning stale xctestruns: {err}",
                products.display()
            );
            return;
        }
    };
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                log::warn!(
                    "wda: failed to read entry in {} while cleaning stale xctestruns: {err}",
                    products.display()
                );
                continue;
            }
        };
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "xctestrun") {
            remove_file_if_exists(&p, "stale xctestrun");
        }
    }
}

fn find_wda_source() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AGENTSCREEN_WDA_SRC")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        if p.join("WebDriverAgent.xcodeproj").is_dir() {
            return Some(p);
        }
        log::warn!(
            "wda: AGENTSCREEN_WDA_SRC {} does not contain WebDriverAgent.xcodeproj; ignoring override",
            p.display()
        );
    }
    let managed = wda_root_dir()?.join(format!("src-v{WDA_VERSION}"));
    managed
        .join("WebDriverAgent.xcodeproj")
        .is_dir()
        .then_some(managed)
}

fn download_wda_source() -> Result<PathBuf, WdaFailure> {
    static DOWNLOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

    let _download_guard = DOWNLOAD_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = wda_root_dir().ok_or_else(|| WdaFailure::DownloadFailed("HOME is unset".into()))?;
    std::fs::create_dir_all(&root).map_err(|e| WdaFailure::DownloadFailed(e.to_string()))?;
    let dest = root.join(format!("src-v{WDA_VERSION}"));
    if dest.join("WebDriverAgent.xcodeproj").is_dir() {
        return Ok(dest);
    }
    let pid = std::process::id();
    let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let archive = root.join(format!("wda-v{WDA_VERSION}-{pid}-{seq}.tar.gz"));
    let mut curl_args: Vec<String> = vec![
        "--http1.1".into(),
        "--retry".into(),
        "2".into(),
        "-fsSL".into(),
    ];
    if let Some(proxy) = super::ios_cd::ddi::detect_system_proxy() {
        log::info!(
            "wda: using macOS system proxy {} for WDA download",
            proxy.curl_arg()
        );
        curl_args.push("-x".into());
        curl_args.push(proxy.curl_arg());
    }
    curl_args.push("-o".into());
    curl_args.push(archive.to_string_lossy().into_owned());
    curl_args.push(WDA_TARBALL_URL.into());
    let out = super::run_cmd_with_timeout(Path::new("/usr/bin/curl"), &curl_args, DOWNLOAD_TIMEOUT)
        .map_err(|e| {
            log::warn!("wda: curl invocation failed: {e}");
            WdaFailure::DownloadFailed(e)
        })?;
    if !out.status.success() {
        remove_file_if_exists(&archive, "partial WDA archive");
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if err.is_empty() {
            format!("curl exited with {}", out.status)
        } else {
            err
        };
        log::warn!("wda: download failed: {detail}");
        return Err(WdaFailure::DownloadFailed(detail));
    }

    let hash_out = super::run_cmd_with_timeout(
        Path::new("/usr/bin/shasum"),
        &["-a", "256", &archive.to_string_lossy()],
        Duration::from_secs(10),
    )
    .map_err(|e| {
        remove_file_if_exists(&archive, "unverified WDA archive");
        log::warn!("wda: shasum invocation failed: {e}");
        WdaFailure::DownloadFailed(e)
    })?;
    if !hash_out.status.success() {
        remove_file_if_exists(&archive, "unverified WDA archive");
        let err = String::from_utf8_lossy(&hash_out.stderr).trim().to_string();
        let detail = if err.is_empty() {
            format!("shasum exited with {}", hash_out.status)
        } else {
            format!("shasum failed ({}): {err}", hash_out.status)
        };
        log::warn!("wda: {detail}");
        return Err(WdaFailure::DownloadFailed(detail));
    }
    let got = String::from_utf8_lossy(&hash_out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    if got != WDA_TARBALL_SHA256 {
        remove_file_if_exists(&archive, "corrupt WDA archive");
        log::warn!(
            "wda: SHA-256 mismatch for WebDriverAgent v{WDA_VERSION}: expected {WDA_TARBALL_SHA256}, got {got}"
        );
        return Err(WdaFailure::DownloadFailed(format!(
            "SHA-256 mismatch for WebDriverAgent v{WDA_VERSION}"
        )));
    }

    let staging = root.join(format!("staging-v{WDA_VERSION}-{pid}-{seq}"));
    remove_dir_if_exists(&staging, "stale WDA staging dir");
    std::fs::create_dir_all(&staging).map_err(|e| WdaFailure::DownloadFailed(e.to_string()))?;
    let tar_out = super::run_cmd_with_timeout(
        Path::new("/usr/bin/tar"),
        &[
            "-xzf",
            &archive.to_string_lossy(),
            "--strip-components=1",
            "-C",
            &staging.to_string_lossy(),
        ],
        Duration::from_secs(30),
    )
    .map_err(|e| {
        remove_file_if_exists(&archive, "WDA archive");
        remove_dir_if_exists(&staging, "WDA staging dir");
        log::warn!("wda: tar invocation failed: {e}");
        WdaFailure::DownloadFailed(e)
    })?;
    remove_file_if_exists(&archive, "extracted WDA archive");
    if !tar_out.status.success() {
        remove_dir_if_exists(&staging, "failed WDA staging dir");
        let stderr = String::from_utf8_lossy(&tar_out.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("tar exited with {}", tar_out.status)
        } else {
            format!("tar failed ({}): {stderr}", tar_out.status)
        };
        log::warn!("wda: failed to extract WebDriverAgent source archive: {detail}");
        return Err(WdaFailure::DownloadFailed(detail));
    }
    if !staging.join("WebDriverAgent.xcodeproj").is_dir() {
        remove_dir_if_exists(&staging, "incomplete WDA staging dir");
        log::warn!("wda: extracted WebDriverAgent archive missing WebDriverAgent.xcodeproj");
        return Err(WdaFailure::DownloadFailed(
            "extracted WebDriverAgent archive missing WebDriverAgent.xcodeproj".into(),
        ));
    }
    if dest.join("WebDriverAgent.xcodeproj").is_dir() {
        remove_dir_if_exists(&staging, "duplicate WDA staging dir");
        return Ok(dest);
    }
    remove_dir_if_exists(&dest, "previous WDA source dir");
    std::fs::rename(&staging, &dest).map_err(|e| {
        remove_dir_if_exists(&staging, "unmoved WDA staging dir");
        log::warn!(
            "wda: failed to move staged source {} -> {}: {e}",
            staging.display(),
            dest.display()
        );
        WdaFailure::DownloadFailed(e.to_string())
    })?;
    Ok(dest)
}

fn detect_xcode() -> bool {
    xcode::full_xcode().is_some()
}

fn detect_team_id() -> Option<String> {
    if let Ok(team) = std::env::var("AGENTSCREEN_WDA_TEAM")
        && !team.trim().is_empty()
    {
        return Some(team.trim().to_string());
    }
    let out = match super::run_cmd_with_timeout(
        Path::new("/usr/bin/security"),
        &["find-identity", "-v", "-p", "codesigning"],
        Duration::from_secs(3),
    ) {
        Ok(out) => out,
        Err(err) => {
            log::warn!("wda: security find-identity failed: {err}");
            return None;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        log::warn!(
            "wda: security find-identity exited with {} ({})",
            out.status,
            stderr.trim()
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_signing_identities(&stdout)
        .into_iter()
        .next()
        .map(|id| id.team_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn idevice_watcher_transitions_running_to_failed_and_clears_active_on_exit() {
        let udid = format!("test-wda-exit-{}", std::process::id());
        {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            g.runners.insert(
                udid.clone(),
                DeviceRunner {
                    phase: WdaPhase::Starting,
                    active: None,
                    generation: 1,
                },
            );
        }

        let changes = Arc::new(AtomicUsize::new(0));
        let changes_cb = Arc::clone(&changes);
        let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            changes_cb.fetch_add(1, Ordering::SeqCst);
        });

        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let attached = attach_idevice_watcher(
            udid.clone(),
            1,
            None,
            async move { exit_rx.await.unwrap_or(Ok(())) },
            on_change,
            false,
        );
        assert!(attached);
        assert_eq!(phase(&udid), WdaPhase::Running);
        assert_eq!(changes.load(Ordering::SeqCst), 1);

        let _ = exit_tx.send(Err("idevice XCTest launch failed: device locked".into()));

        let deadline = Instant::now() + Duration::from_secs(2);
        while phase(&udid) == WdaPhase::Running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(phase(&udid), WdaPhase::Failed(WdaFailure::Locked));
        assert_eq!(changes.load(Ordering::SeqCst), 2);
        {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            assert!(g.runners.get(&udid).is_some_and(|r| r.active.is_none()));
            g.runners.remove(&udid);
        }
    }

    #[test]
    fn idevice_watcher_is_noop_after_generation_bump_and_stop_aborts_task() {
        let udid = format!("test-wda-gen-{}", std::process::id());
        {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            g.runners.insert(
                udid.clone(),
                DeviceRunner {
                    phase: WdaPhase::Starting,
                    active: None,
                    generation: 1,
                },
            );
        }

        let changes = Arc::new(AtomicUsize::new(0));
        let changes_cb = Arc::clone(&changes);
        let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            changes_cb.fetch_add(1, Ordering::SeqCst);
        });

        let bg_task = runtime::rt().spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let abort = bg_task.abort_handle();
        let (_hold_tx, exit_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        assert!(attach_idevice_watcher(
            udid.clone(),
            1,
            Some(abort),
            async move { exit_rx.await.unwrap_or(Ok(())) },
            Arc::clone(&on_change),
            false,
        ));
        assert_eq!(phase(&udid), WdaPhase::Running);
        assert_eq!(changes.load(Ordering::SeqCst), 1);

        stop_for_device(&udid);
        assert_eq!(phase(&udid), WdaPhase::Idle);

        // Background runner task must be aborted by stop_for_device.
        let join_res = runtime::rt()
            .block_on(async { tokio::time::timeout(Duration::from_secs(2), bg_task).await });
        assert!(
            matches!(join_res, Ok(Err(e)) if e.is_cancelled()),
            "expected cancelled runner task"
        );

        // Stale exit callback from generation 1 must be a complete no-op.
        handle_idevice_exit(&udid, 1, "device locked", on_change, false);
        assert_eq!(phase(&udid), WdaPhase::Idle);
        assert_eq!(changes.load(Ordering::SeqCst), 1);

        manager()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .runners
            .remove(&udid);
    }

    #[test]
    fn skips_xcode_fallback_on_terminal_device_states_only() {
        assert!(should_skip_xcode_fallback(&WdaFailure::UntrustedCert));
        assert!(should_skip_xcode_fallback(&WdaFailure::DeveloperModeOff));
        assert!(should_skip_xcode_fallback(&WdaFailure::Locked));
        assert!(should_skip_xcode_fallback(&WdaFailure::DeviceNotPaired));
        assert!(should_skip_xcode_fallback(&WdaFailure::DeviceOffline));

        assert!(!should_skip_xcode_fallback(&WdaFailure::ProfileExpired));
        assert!(!should_skip_xcode_fallback(&WdaFailure::DdiNotMounted));
        assert!(!should_skip_xcode_fallback(&WdaFailure::CommandFailed(
            "transient".into()
        )));
    }

    #[test]
    fn drain_pipe_lines_preserves_lines_across_non_utf8_output() {
        let data: &[u8] = b"first line\n\xff\xfe invalid utf8\nerror: real failure\n";
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        drain_pipe_lines(
            Box::new(std::io::Cursor::new(data.to_vec())),
            &logs,
            "stderr",
        );
        let lines = logs.lock().unwrap();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0], "first line");
        assert!(lines[1].contains("invalid utf8"), "{lines:?}");
        assert_eq!(lines[2], "error: real failure");
    }
}
