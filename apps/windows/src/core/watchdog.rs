//! Synchronized `SudoVDA` watchdog heartbeat, pending cleanup retry, and CCD
//! reconciliation loop for [`super::WindowsCore`].

use super::backend::HostBackend;
use super::elements::ElementTable;
use super::handover::return_windows;
use super::press::{release_displays, stop_moves};
use super::queue::{InputQueueState, unregister_queue_display_locked};
use super::{DisplayRegistry, ManagedDisplay};
use crate::win::ccd::find_by_target;
use crate::win::cursor_guard::build_guard_layout;
use crate::win::input::LoanCancel;
use crate::win::sudovda::{VirtualDisplayWatchdog, WinGuid};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::HashSet;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

const WATCHDOG_MAX_FAILURES: u32 = 3;

pub(super) struct WatchdogState {
    pub(super) running: bool,
    pub(super) stop: bool,
}

impl WatchdogState {
    pub(super) fn new() -> Self {
        Self {
            running: false,
            stop: false,
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal watchdog lifecycle coordinator with explicit shared state arcs"
)]
pub(super) fn ensure_running(
    thread_slot: &Mutex<Option<JoinHandle<()>>>,
    watchdog_state: &Arc<(Mutex<WatchdogState>, Condvar)>,
    backend: &Arc<dyn HostBackend>,
    registry: &Arc<Mutex<DisplayRegistry>>,
    queue_state: &Arc<Mutex<InputQueueState>>,
    elements: &Arc<Mutex<ElementTable>>,
    takeover_displays: &Arc<Mutex<HashSet<u64>>>,
    loan_cancel: &LoanCancel,
    placement: &Arc<RwLock<u64>>,
    pending_cleanup: &Arc<Mutex<Vec<WinGuid>>>,
    last_err: &Arc<Mutex<Option<String>>>,
    interval_override: Option<Duration>,
) {
    let mut slot = thread_slot.lock();
    let (state_lock, cvar) = &**watchdog_state;
    let mut state = state_lock.lock();
    if state.stop {
        return;
    }
    if state.running {
        cvar.notify_all();
        return;
    }
    let prev = slot.take();
    state.running = true;
    drop(state);
    if let Some(handle) = prev {
        handle.join().ok();
    }

    let interval = interval_override.unwrap_or_else(|| {
        let cfg = backend.watchdog_config().unwrap_or(VirtualDisplayWatchdog {
            timeout: 0,
            countdown: 0,
        });
        watchdog_ping_interval(cfg)
    });
    let backend = Arc::clone(backend);
    let registry = Arc::clone(registry);
    let queue_state = Arc::clone(queue_state);
    let elements = Arc::clone(elements);
    let takeover_displays = Arc::clone(takeover_displays);
    let loan_cancel = loan_cancel.clone();
    let placement = Arc::clone(placement);
    let pending_cleanup = Arc::clone(pending_cleanup);
    let state_arc = Arc::clone(watchdog_state);
    let last_err = Arc::clone(last_err);
    let spawned = std::thread::Builder::new()
        .name("sudovda-watchdog".into())
        .spawn(move || {
            run_watchdog_loop(
                &backend,
                &registry,
                &queue_state,
                &elements,
                &takeover_displays,
                &loan_cancel,
                &placement,
                &pending_cleanup,
                &state_arc,
                &last_err,
                interval,
            );
        });
    match spawned {
        Ok(handle) => *slot = Some(handle),
        Err(err) => {
            tracing::error!(%err, "windows: failed to spawn SudoVDA watchdog thread");
            state_lock.lock().running = false;
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal watchdog thread entry with explicit shared state references"
)]
fn run_watchdog_loop(
    backend: &Arc<dyn HostBackend>,
    registry: &Arc<Mutex<DisplayRegistry>>,
    queue_state: &Arc<Mutex<InputQueueState>>,
    elements: &Arc<Mutex<ElementTable>>,
    takeover_displays: &Arc<Mutex<HashSet<u64>>>,
    loan_cancel: &LoanCancel,
    placement: &Arc<RwLock<u64>>,
    pending_cleanup: &Arc<Mutex<Vec<WinGuid>>>,
    watchdog_state: &Arc<(Mutex<WatchdogState>, Condvar)>,
    last_err: &Arc<Mutex<Option<String>>>,
    interval: Duration,
) {
    let mut consecutive_failures = 0u32;
    let (state_lock, cvar) = &**watchdog_state;
    loop {
        let mut state = state_lock.lock();
        if state.stop || (registry.lock().displays.is_empty() && pending_cleanup.lock().is_empty())
        {
            state.running = false;
            return;
        }
        let _ = cvar.wait_for(&mut state, interval);
        if state.stop || (registry.lock().displays.is_empty() && pending_cleanup.lock().is_empty())
        {
            state.running = false;
            return;
        }
        drop(state);

        retry_pending_cleanup(backend, pending_cleanup);

        if registry.lock().displays.is_empty() {
            consecutive_failures = 0;
            continue;
        }
        match backend.ping_driver() {
            Ok(()) => {
                consecutive_failures = 0;
                *last_err.lock() = None;
            }
            Err(err) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!(
                    %err,
                    consecutive_failures,
                    "windows: SudoVDA watchdog ping failed"
                );
                if consecutive_failures >= WATCHDOG_MAX_FAILURES {
                    *last_err.lock() = Some(format!(
                        "SudoVDA watchdog heartbeat failed {consecutive_failures} times: {err}"
                    ));
                    reconcile_displays_against_ccd(
                        backend,
                        registry,
                        queue_state,
                        elements,
                        takeover_displays,
                        loan_cancel,
                        placement,
                    );
                }
            }
        }
    }
}

fn retry_pending_cleanup(
    backend: &Arc<dyn HostBackend>,
    pending_cleanup: &Arc<Mutex<Vec<WinGuid>>>,
) {
    let batch: Vec<WinGuid> = std::mem::take(&mut *pending_cleanup.lock());
    let mut remaining = Vec::new();
    for guid in batch {
        if let Err(err) = backend.remove_display(guid) {
            tracing::warn!(%err, "windows: pending display removal retry failed");
            remaining.push(guid);
        }
    }
    if !remaining.is_empty() {
        let mut guard = pending_cleanup.lock();
        for guid in remaining {
            if !guard.contains(&guid) {
                guard.push(guid);
            }
        }
    }
}

/// Evict managed displays only when CCD confirms their target is no longer active.
///
/// Captures the candidate display IDs before querying CCD so a display registered
/// concurrently while `query_active_displays` runs is never evicted by a stale snapshot.
pub(super) fn reconcile_displays_against_ccd(
    backend: &Arc<dyn HostBackend>,
    registry: &Arc<Mutex<DisplayRegistry>>,
    queue_state: &Arc<Mutex<InputQueueState>>,
    elements: &Arc<Mutex<ElementTable>>,
    takeover_displays: &Arc<Mutex<HashSet<u64>>>,
    loan_cancel: &LoanCancel,
    placement: &RwLock<u64>,
) {
    let snapshot_ids: HashSet<u64> = registry.lock().displays.keys().copied().collect();
    if snapshot_ids.is_empty() {
        return;
    }
    match backend.query_active_displays() {
        Ok(active) => {
            let gone = |id: &u64, d: &ManagedDisplay| {
                snapshot_ids.contains(id)
                    && find_by_target(&active, d.adapter_luid, d.target_id).is_none()
            };
            let missing: Vec<u64> = {
                let reg = registry.lock();
                let missing = reg.displays.iter().filter(|(id, d)| gone(id, d));
                missing.map(|(id, _)| *id).collect()
            };
            if !missing.is_empty() {
                // A held key keeps the placement lock until its display leaves the queue.
                for id in &missing {
                    unregister_queue_display_locked(queue_state, loan_cancel, *id);
                }
                stop_moves(backend, registry, &missing);
                let mut revision = placement.write();
                *revision = revision.wrapping_add(1);
                let evicted: Vec<(u64, ManagedDisplay)> = registry
                    .lock()
                    .displays
                    .extract_if(|id, d| gone(id, d))
                    .collect();
                release_displays(backend, registry, evicted.iter().map(|(_, d)| d));
                for (id, display) in &evicted {
                    takeover_displays.lock().remove(id);
                    elements.lock().clear_display(*id);
                    if let Err(err) =
                        return_windows(backend, registry, elements, queue_state, display)
                    {
                        tracing::warn!(display_id = id, %err, "windows: could not return handed-over windows");
                    }
                }
            }
            let remaining_targets: HashSet<_> = registry
                .lock()
                .displays
                .values()
                .map(|d| (d.adapter_luid, d.target_id))
                .collect();
            let layout = build_guard_layout(&active, &remaining_targets, &HashSet::new());
            backend.update_cursor_guard(layout);
        }
        Err(err) => {
            tracing::warn!(
                %err,
                "windows: CCD query failed during watchdog reconciliation; retaining registry entries"
            );
        }
    }
}

pub fn watchdog_ping_interval(cfg: VirtualDisplayWatchdog) -> Duration {
    let secs = if cfg.timeout > 0 {
        (u64::from(cfg.timeout) / 3).clamp(1, 5)
    } else {
        2
    };
    Duration::from_secs(secs)
}
