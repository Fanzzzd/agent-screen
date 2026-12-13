//! Agent Screen's built-in WebDriverAgent runner per USB iPhone: its phase
//! (Idle, Starting, Running, Failed), the host's Xcode readiness, and
//! start/stop. The run itself is in `launch`.

use super::build::{detect_team_id, detect_xcode, find_xctestrun};
use super::launch::{kill_slot, run_for_device};
use crate::phone::wda::WdaTarget;
use crate::phone::xcode;
use agent_screen_model::wda::{WdaFailure, WdaPhase};
use std::collections::HashMap;
use std::process::Child;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

const ENV_CACHE_TTL: Duration = Duration::from_secs(10);

/// Host Mac readiness for building and launching WebDriverAgent over USB.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WdaEnvironment {
    pub(crate) has_xcode: bool,
    pub(crate) team_id: Option<String>,
    pub(crate) has_xctestrun: bool,
}

pub(super) enum ActiveRunner {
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
                let mut guard = cancel.lock().unwrap_or_else(PoisonError::into_inner);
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

pub(super) struct DeviceRunner {
    pub(super) phase: WdaPhase,
    pub(super) active: Option<ActiveRunner>,
    pub(super) generation: u64,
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
pub(super) struct WdaManager {
    pub(super) runners: HashMap<String, DeviceRunner>,
    env_cache: Option<(Instant, WdaEnvironment)>,
}

pub(super) fn manager() -> &'static Mutex<WdaManager> {
    static MANAGER: OnceLock<Mutex<WdaManager>> = OnceLock::new();
    MANAGER.get_or_init(|| Mutex::new(WdaManager::default()))
}

/// Return cached host WDA environment (never blocks UI render threads).
pub(crate) fn cached_environment() -> WdaEnvironment {
    if xcode::no_xcode_override() {
        return WdaEnvironment {
            has_xcode: false,
            team_id: std::env::var("AGENTSCREEN_WDA_TEAM")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            has_xctestrun: find_xctestrun().is_some(),
        };
    }
    let g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
pub(crate) fn probe_environment(force: bool) -> WdaEnvironment {
    if !force && !xcode::no_xcode_override() {
        let g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
        .unwrap_or_else(PoisonError::into_inner)
        .env_cache = Some((Instant::now(), env.clone()));
    env
}

/// Current setup/run phase of Agent Screen's built-in WDA runner for `udid`.
pub(crate) fn phase(udid: &str) -> WdaPhase {
    manager()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .runners
        .get(udid)
        .map(|r| r.phase.clone())
        .unwrap_or(WdaPhase::Idle)
}

/// Diagnostics snapshot for `debugPhones`.
pub(crate) fn debug_state() -> serde_json::Value {
    let g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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

pub(super) fn set_phase(
    udid: &str,
    generation: u64,
    phase: WdaPhase,
    on_change: &(dyn Fn() + Send + Sync),
) {
    let changed = {
        let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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

pub(super) fn generation_current(udid: &str, generation: u64) -> bool {
    manager()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .runners
        .get(udid)
        .is_some_and(|r| r.generation == generation)
}

pub(super) fn clear_active_if_current(udid: &str, generation: u64) -> bool {
    let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
    let Some(entry) = g.runners.get_mut(udid) else {
        return false;
    };
    if entry.generation != generation {
        return false;
    }
    entry.active = None;
    true
}

/// Start (and build/sign if needed) `WebDriverAgentRunner` on a WDA-routed USB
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
        let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
            run_for_device(&target, generation, &on_change_bg);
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

/// Stop any managed WDA runner (`idevice` `XCTest` or `xcodebuild`) for `udid`.
pub(crate) fn stop_for_device(udid: &str) {
    let active = {
        let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
pub(crate) fn shutdown_all() {
    let active: Vec<ActiveRunner> = {
        let mut g = manager().lock().unwrap_or_else(PoisonError::into_inner);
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
