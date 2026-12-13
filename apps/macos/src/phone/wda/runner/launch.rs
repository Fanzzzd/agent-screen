//! One WebDriverAgent run: an installed runner over `idevice` `XCTest` first,
//! otherwise `xcodebuild test-without-building`, watched until it exits and
//! rebuilt automatically when a free signing profile expires.

use super::build::{ensure_built, find_xctestrun, remove_stale_xctestruns};
use super::idevice::{ManagedIdeviceWdaStart, start_installed_wda_managed};
use super::manager::{
    ActiveRunner, WdaEnvironment, clear_active_if_current, generation_current, manager,
    probe_environment, set_phase,
};
use crate::phone::exec;
use crate::phone::runtime;
use crate::phone::wda::probe::probe_now;
use crate::phone::wda::{WdaTarget, invalidate_probe};
use agent_screen_model::wda::{WdaFailure, WdaPhase, classify_xcodebuild_error};
use std::future::Future;
use std::io::{BufRead, BufReader, Read};
use std::ops::ControlFlow;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const IDEVICE_READINESS_TIMEOUT: Duration = Duration::from_secs(45);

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
        let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
    invalidate_probe(&udid);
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
        handle_idevice_exit(&udid, generation, &err_msg, &on_change, allow_xcode_rebuild);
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
    on_change: &Arc<dyn Fn() + Send + Sync>,
    allow_xcode_rebuild: bool,
) {
    if !clear_active_if_current(udid, generation) {
        return;
    }
    invalidate_probe(udid);
    let failure = classify_xcodebuild_error(err_msg);
    log::warn!("wda {udid}: idevice XCTest runner exited ({err_msg}) -> {failure:?}");
    if allow_xcode_rebuild && failure.should_auto_rebuild() {
        let udid_owned = udid.to_string();
        let on_change_bg = Arc::clone(on_change);
        let failure_bg = failure;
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

/// Fast pure-Rust path: if `WebDriverAgentRunner` is already installed on
/// the iPhone, launch it directly via `idevice`'s `XCUITestService` over RSD
/// or lockdown (zero Xcode, zero `xcodebuild`, zero sudo). Breaks when the
/// run is settled; otherwise continues to Xcode with the `idevice` failure.
fn start_installed(
    udid: &str,
    generation: u64,
    on_change: &Arc<dyn Fn() + Send + Sync>,
) -> ControlFlow<(), Option<WdaFailure>> {
    match start_installed_wda_managed(udid, IDEVICE_READINESS_TIMEOUT) {
        ManagedIdeviceWdaStart::Started(task) => {
            if !generation_current(udid, generation) {
                task.abort();
                return ControlFlow::Break(());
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
                Arc::clone(on_change),
                true,
            ) {
                log::info!("wda {udid}: started installed runner directly via idevice XCTest");
            }
            ControlFlow::Break(())
        }
        ManagedIdeviceWdaStart::NotInstalled => {
            log::info!("wda {udid}: no installed WDA runner found on device; trying Xcode setup");
            ControlFlow::Continue(None)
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
                return ControlFlow::Break(());
            }
            log::warn!(
                "wda {udid}: idevice XCTest launch failed ({err} -> {classified:?}); falling back to Xcode"
            );
            ControlFlow::Continue(Some(classified))
        }
    }
}

pub(super) fn run_for_device(
    target: &WdaTarget,
    generation: u64,
    on_change: &Arc<dyn Fn() + Send + Sync>,
) {
    let udid = target.serial();
    if probe_now(target) {
        invalidate_probe(udid);
        set_phase(udid, generation, WdaPhase::Running, on_change.as_ref());
        return;
    }

    let ControlFlow::Continue(idevice_failure) = start_installed(udid, generation, on_change)
    else {
        return;
    };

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
                let mut buf = logs.lock().unwrap_or_else(PoisonError::into_inner);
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

/// Captured `xcodebuild` output lines, for classifying a failure.
type Logs = Arc<Mutex<Vec<String>>>;

/// Start `xcodebuild test-without-building` for `udid` with reader threads
/// collecting its output.
fn spawn_xcodebuild(udid: &str, xctestrun: &Path) -> Result<(Child, Logs), WdaFailure> {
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
            return Err(WdaFailure::CommandFailed(format!(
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
    Ok((child, logs))
}

/// Make the spawned `xcodebuild` this phone's active runner, or kill it
/// when the run was cancelled meanwhile.
fn adopt_xcodebuild(udid: &str, generation: u64, child_slot: &Arc<Mutex<Option<Child>>>) -> bool {
    let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
    let Some(entry) = g.runners.get_mut(udid) else {
        drop(g);
        kill_slot(child_slot);
        return false;
    };
    if entry.generation != generation {
        drop(g);
        kill_slot(child_slot);
        return false;
    }
    entry.active = Some(ActiveRunner::Xcode(child_slot.clone()));
    true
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
    let (child, logs) = match spawn_xcodebuild(udid, xctestrun) {
        Ok(spawned) => spawned,
        Err(failure) => return LaunchOutcome::Failed(failure),
    };
    let child_slot = Arc::new(Mutex::new(Some(child)));
    if !adopt_xcodebuild(udid, generation, &child_slot) {
        return LaunchOutcome::Stopped;
    }

    let mut announced_running = false;
    let started = Instant::now();
    loop {
        if !generation_current(udid, generation) {
            kill_slot(&child_slot);
            return LaunchOutcome::Stopped;
        }
        let exited = {
            let mut guard = child_slot.lock().unwrap_or_else(PoisonError::into_inner);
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
                invalidate_probe(udid);
                return LaunchOutcome::Failed(WdaFailure::CommandFailed(format!(
                    "failed to monitor xcodebuild process: {err}"
                )));
            }
        };
        if let Some(status) = exited {
            if !clear_active_if_current(udid, generation) {
                return LaunchOutcome::Stopped;
            }
            invalidate_probe(udid);
            // Brief settle for log reader threads to flush the last error lines.
            std::thread::sleep(Duration::from_millis(120));
            let combined = logs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .join("\n");
            let classified = classify_xcodebuild_error(&combined);
            log::warn!(
                "wda {udid}: xcodebuild exited ({status}) -> {classified:?}: {}",
                classified.summary_en()
            );
            return LaunchOutcome::Failed(classified);
        }

        let usb_target = WdaTarget::usb_wda(udid);
        if !announced_running && probe_now(&usb_target) {
            announced_running = true;
            log::info!(
                "wda {udid}: WebDriverAgent answering in {} ms",
                started.elapsed().as_millis()
            );
            invalidate_probe(udid);
            set_phase(udid, generation, WdaPhase::Running, on_change);
        } else if !announced_running && started.elapsed() >= STARTUP_TIMEOUT {
            kill_slot(&child_slot);
            if !clear_active_if_current(udid, generation) {
                return LaunchOutcome::Stopped;
            }
            invalidate_probe(udid);
            let combined = logs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .join("\n");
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

pub(super) fn kill_slot(slot: &Arc<Mutex<Option<Child>>>) {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::wda::runner::manager::{DeviceRunner, phase, stop_for_device};
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    #[test]
    fn idevice_watcher_transitions_running_to_failed_and_clears_active_on_exit() {
        let udid = format!("test-wda-exit-{}", std::process::id());
        {
            let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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

        exit_tx
            .send(Err("idevice XCTest launch failed: device locked".into()))
            .ok();

        let deadline = Instant::now() + Duration::from_secs(2);
        while phase(&udid) == WdaPhase::Running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(phase(&udid), WdaPhase::Failed(WdaFailure::Locked));
        assert_eq!(changes.load(Ordering::SeqCst), 2);
        {
            let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
            assert!(g.runners.get(&udid).is_some_and(|r| r.active.is_none()));
            g.runners.remove(&udid);
        }
    }

    #[test]
    fn idevice_watcher_is_noop_after_generation_bump_and_stop_aborts_task() {
        let udid = format!("test-wda-gen-{}", std::process::id());
        {
            let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
        handle_idevice_exit(&udid, 1, "device locked", &on_change, false);
        assert_eq!(phase(&udid), WdaPhase::Idle);
        assert_eq!(changes.load(Ordering::SeqCst), 1);

        manager()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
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
