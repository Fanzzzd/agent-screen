//! Per-phone Viewer scroll worker, separate from the pointer FIFO so slow
//! window lookups or rapid trackpad streams never backlog pointer-up or
//! disconnect cleanup. Dispatch splits on the phone's wheel: `Swipe` wheels
//! become discrete scroll actions, window-backed phones resolve their window
//! once per trackpad gesture, and other `Live` wheels stream through the hub.

use super::super::window::PhoneWindow;
use super::super::{ActionKind, ActionRequest, DirectInput, ScrollPhase, as_user, hub};
use super::scroll_queue::{PendingScroll, ScrollGesture, ScrollQueueState, coalesced_swipe_scroll};
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use agent_screen_model::phone_caps::WheelMode;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

pub(super) struct ScrollWorker {
    pub(super) state: Mutex<ScrollQueueState<PhoneWindow>>,
    pub(super) ready: Condvar,
}

impl ScrollWorker {
    fn state(&self) -> MutexGuard<'_, ScrollQueueState<PhoneWindow>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_current(&self, popped_gen: u64) -> bool {
        self.state().generation == popped_gen
    }
}

type ScrollWorkerMap = HashMap<PhoneId, Arc<ScrollWorker>>;

pub(super) fn scroll_workers() -> MutexGuard<'static, ScrollWorkerMap> {
    static WORKERS: OnceLock<Mutex<ScrollWorkerMap>> = OnceLock::new();
    WORKERS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Dispatch a window-backed scroll event under one shared
/// `ScrollQueueState` mutex protecting `generation` and `active` gesture state:
/// - `resolve_live` (which may run `simctl`) ALWAYS runs with the lock released.
/// - Every `generation == popped_gen` check, `active` update, and in-process
///   `send` runs atomically under the lock so `released()` can never clear a
///   gesture and then have a stale `Began`, `Changed`, or `Ended` restore or
///   post into the disconnected phone.
/// - Trackpad gestures (`Began` -> `Changed*` -> `Ended`) resolve once at
///   `Began`, while discrete wheel ticks (`Changed` with no active gesture, or
///   `None`) resolve live and fail closed.
pub(super) fn dispatch_scroll_with_tracking<T: Copy>(
    state: &Mutex<ScrollQueueState<T>>,
    popped_gen: u64,
    input: DirectInput,
    resolve_live: impl FnOnce() -> Result<T, String>,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) -> Result<(), String> {
    let DirectInput::Scroll { phase, .. } = input else {
        return Err("expected scroll input".into());
    };
    let lock = || state.lock().unwrap_or_else(PoisonError::into_inner);
    match phase {
        ScrollPhase::Began => {
            {
                let mut g = lock();
                if g.generation != popped_gen {
                    return Ok(());
                }
                g.active = None;
            }
            let resolved = resolve_live();
            let mut g = lock();
            if g.generation != popped_gen {
                return Ok(());
            }
            match resolved {
                Ok(target) => {
                    g.active = Some(ScrollGesture::Active(target));
                    send(target, input)
                }
                Err(err) => {
                    g.active = Some(ScrollGesture::Rejected);
                    Err(err)
                }
            }
        }
        ScrollPhase::Changed => {
            {
                let g = lock();
                if g.generation != popped_gen {
                    return Ok(());
                }
                match g.active {
                    Some(ScrollGesture::Active(target)) => return send(target, input),
                    Some(ScrollGesture::Rejected) => return Ok(()),
                    None => {}
                }
            }
            let resolved = resolve_live();
            let g = lock();
            if g.generation != popped_gen {
                return Ok(());
            }
            send(resolved?, input)
        }
        ScrollPhase::Ended => {
            let mut g = lock();
            if g.generation != popped_gen {
                return Ok(());
            }
            match g.active.take() {
                Some(ScrollGesture::Active(target)) => send(target, input),
                Some(ScrollGesture::Rejected) | None => Ok(()),
            }
        }
        ScrollPhase::None => {
            {
                let mut g = lock();
                if g.generation != popped_gen {
                    return Ok(());
                }
                g.active = None;
            }
            let resolved = resolve_live();
            let g = lock();
            if g.generation != popped_gen {
                return Ok(());
            }
            send(resolved?, input)
        }
    }
}

/// Drop queued swipe-wheel bursts for `phone_id` when pointer or typing
/// input arrives, so a late swipe never lands after the user's next input.
pub(super) fn cancel_pending_swipe_scroll(phone_id: &str) {
    let worker = scroll_workers().get(phone_id).cloned();
    if let Some(worker) = worker {
        let mut guard = worker.state();
        if guard.swipe_mode {
            guard.clear_and_bump();
            drop(guard);
            worker.ready.notify_one();
        }
    }
}

fn dispatch_scroll_for_worker(
    info: &PhoneInfo,
    input: DirectInput,
    worker: &ScrollWorker,
    popped_gen: u64,
) -> Result<(), String> {
    if hub::caps(info).wheel == WheelMode::Swipe {
        if !worker.is_current(popped_gen) {
            return Ok(());
        }
        let DirectInput::Scroll { x, y, dx, dy, .. } = input else {
            return Err("expected scroll input".into());
        };
        let Some((dir, amount)) = coalesced_swipe_scroll(dx, dy) else {
            return Ok(());
        };
        let req = ActionRequest {
            coordinate: Some((x, y)),
            scroll_direction: Some(dir),
            scroll_amount: Some(amount),
            ..ActionRequest::new(ActionKind::Scroll)
        };
        return hub::perform(info, &req).map(|_| ()).map_err(Into::into);
    }

    if let Some(find_window) = hub::phone_window_lookup(info.route) {
        return dispatch_scroll_with_tracking(
            &worker.state,
            popped_gen,
            input,
            || find_window(info),
            |window, input| window.send(input),
        );
    }

    if !worker.is_current(popped_gen) {
        return Ok(());
    }
    hub::live_input(info, input).map_err(Into::into)
}

/// Wait for the next scroll to send, honoring a swipe burst's debounce.
/// `None` once the worker shuts down with nothing left to send.
fn next_scroll(worker: &ScrollWorker) -> Option<(PendingScroll, u64)> {
    let mut guard = worker.state();
    loop {
        if guard.items.is_empty() {
            if guard.shutdown {
                return None;
            }
            guard = worker
                .ready
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        if let Some(until) = guard.swipe_debounce_until {
            let now = Instant::now();
            if now < until {
                let (next_guard, _) = worker
                    .ready
                    .wait_timeout(guard, until - now)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
                continue;
            }
            guard.swipe_debounce_until = None;
        }
        let item = guard.items.pop_front()?;
        return Some((item, guard.generation));
    }
}

fn run_scroll_worker(worker: &ScrollWorker) {
    while let Some((item, popped_gen)) = next_scroll(worker) {
        let input = DirectInput::Scroll {
            x: item.x,
            y: item.y,
            dx: item.dx,
            dy: item.dy,
            phase: item.phase,
        };
        let result = as_user(|| dispatch_scroll_for_worker(&item.info, input, worker, popped_gen));
        if let Some(cb) = item.on_done {
            cb(result);
        }
    }
}

/// The scroll worker for `phone_id`, started on first use.
fn scroll_worker(phone_id: &str) -> Result<Arc<ScrollWorker>, String> {
    let mut map = scroll_workers();
    if let Some(existing) = map.get(phone_id) {
        return Ok(existing.clone());
    }
    let worker = Arc::new(ScrollWorker {
        state: Mutex::new(ScrollQueueState::default()),
        ready: Condvar::new(),
    });
    let worker_bg = worker.clone();
    std::thread::Builder::new()
        .name(format!("phone-scroll-{phone_id}"))
        .spawn(move || run_scroll_worker(&worker_bg))
        .map_err(|err| {
            log::warn!("phone: failed to spawn scroll worker for {phone_id}: {err}");
            format!("failed to start scroll worker: {err}")
        })?;
    map.insert(phone_id.to_string(), worker.clone());
    Ok(worker)
}

/// Queue a Viewer scroll event on a dedicated per-phone coalescing scroll
/// worker separate from the pointer FIFO, so slow `simctl` lookups or rapid
/// trackpad scroll streams never backlog pointer-up or disconnect cleanup.
pub(crate) fn enqueue_viewer_scroll(
    info: PhoneInfo,
    input: DirectInput,
    on_done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    let DirectInput::Scroll {
        x,
        y,
        dx,
        dy,
        phase,
    } = input
    else {
        log::warn!(
            "phone: enqueue_viewer_scroll called with non-scroll input for {}",
            info.id
        );
        on_done(Err("expected scroll input".into()));
        return;
    };
    let wheel = hub::caps(&info).wheel;
    let worker = match scroll_worker(&info.id) {
        Ok(worker) => worker,
        Err(err) => {
            on_done(Err(err));
            return;
        }
    };
    worker.state().push(
        PendingScroll {
            info,
            x,
            y,
            dx,
            dy,
            phase,
            on_done: Some(Box::new(on_done)),
        },
        wheel,
    );
    worker.ready.notify_one();
}

/// Clear the active scroll gesture and queued scrolls of `phone_id`.
pub(super) fn release(phone_id: &str) {
    let worker = scroll_workers().get(phone_id).cloned();
    if let Some(worker) = worker {
        worker.state().clear_and_bump();
        worker.ready.notify_one();
    }
}

/// Stop and reap the scroll worker of `phone_id`.
pub(super) fn stop(phone_id: &str) {
    let worker = scroll_workers().remove(phone_id);
    if let Some(worker) = worker {
        {
            let mut guard = worker.state();
            guard.clear_and_bump();
            guard.shutdown = true;
        }
        worker.ready.notify_all();
    }
}
