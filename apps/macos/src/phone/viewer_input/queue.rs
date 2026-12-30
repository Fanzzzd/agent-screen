//! Per-phone FIFO worker for Viewer pointer, typing and action jobs, so they
//! run in strict order on one thread per phone. Consecutive drags coalesce
//! to the latest point and consecutive typing batches into one `Type`.

use super::super::{DirectInput, PhoneAction, as_user, hub};
use super::InputDone;
use super::scroll::cancel_pending_swipe_scroll;
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};

pub(super) enum ViewerQueueItem {
    Drag {
        info: PhoneInfo,
        x: f64,
        y: f64,
        route_gen: u64,
        on_done: Option<InputDone>,
    },
    Type {
        info: PhoneInfo,
        text: String,
        route_gen: u64,
        on_done: Option<InputDone>,
    },
    Job(Box<dyn FnOnce() + Send>),
    Teardown(Box<dyn FnOnce() + Send>),
}

#[derive(Default)]
pub(super) struct ViewerInputQueue {
    pub(super) items: VecDeque<ViewerQueueItem>,
    pub(super) shutdown: bool,
}

impl ViewerInputQueue {
    pub(super) fn push_drag(
        &mut self,
        info: PhoneInfo,
        x: f64,
        y: f64,
        on_done: Option<InputDone>,
    ) {
        let route_gen = hub::route_generation(&info.id);
        if let Some(ViewerQueueItem::Drag {
            info: prev_info,
            x: prev_x,
            y: prev_y,
            route_gen: prev_gen,
            on_done: prev_done,
        }) = self.items.back_mut()
            && prev_info.id == info.id
            && *prev_gen == route_gen
        {
            *prev_info = info;
            *prev_x = x;
            *prev_y = y;
            if let Some(old_cb) = prev_done.take() {
                old_cb(Ok(()));
            }
            *prev_done = on_done;
            return;
        }
        self.items.push_back(ViewerQueueItem::Drag {
            info,
            x,
            y,
            route_gen,
            on_done,
        });
    }

    pub(super) fn push_type(&mut self, info: PhoneInfo, text: String, on_done: Option<InputDone>) {
        let route_gen = hub::route_generation(&info.id);
        if let Some(ViewerQueueItem::Type {
            info: prev_info,
            text: prev_text,
            route_gen: prev_gen,
            on_done: prev_done,
        }) = self.items.back_mut()
            && prev_info.id == info.id
            && *prev_gen == route_gen
        {
            *prev_info = info;
            prev_text.push_str(&text);
            if let Some(old_cb) = prev_done.take() {
                old_cb(Ok(()));
            }
            *prev_done = on_done;
            return;
        }
        self.items.push_back(ViewerQueueItem::Type {
            info,
            text,
            route_gen,
            on_done,
        });
    }

    pub(super) fn push_job(&mut self, job: Box<dyn FnOnce() + Send>) {
        self.items.push_back(ViewerQueueItem::Job(job));
    }

    pub(super) fn push_teardown(&mut self, job: Box<dyn FnOnce() + Send>) {
        self.items.push_back(ViewerQueueItem::Teardown(job));
    }

    pub(super) fn cancel_pending_input(&mut self) {
        self.items
            .retain(|item| matches!(item, ViewerQueueItem::Teardown(_)));
    }

    pub(super) fn pop_front(&mut self) -> Option<ViewerQueueItem> {
        self.items.pop_front()
    }
}

pub(super) struct ViewerInputWorker {
    queue: Mutex<ViewerInputQueue>,
    pub(super) ready: Condvar,
}

impl ViewerInputWorker {
    pub(super) fn queue(&self) -> MutexGuard<'_, ViewerInputQueue> {
        self.queue.lock()
    }
}

type ViewerQueueMap = HashMap<PhoneId, Arc<ViewerInputWorker>>;

pub(super) fn viewer_queues() -> MutexGuard<'static, ViewerQueueMap> {
    static QUEUES: OnceLock<Mutex<ViewerQueueMap>> = OnceLock::new();
    QUEUES.get_or_init(|| Mutex::new(HashMap::new())).lock()
}

/// Wait for the next queued item; `None` once the worker shuts down with
/// nothing left to run.
fn next_item(worker: &ViewerInputWorker) -> Option<ViewerQueueItem> {
    let mut guard = worker.queue();
    loop {
        if let Some(item) = guard.pop_front() {
            return Some(item);
        }
        if guard.shutdown {
            return None;
        }
        worker.ready.wait(&mut guard);
    }
}

/// Run one queued item as the user's own input (`as_user`).
fn run_item(item: ViewerQueueItem) {
    match item {
        ViewerQueueItem::Drag {
            info,
            x,
            y,
            route_gen,
            on_done,
        } => {
            let res = as_user(|| {
                hub::live_input_at_generation(&info, DirectInput::PointerDrag { x, y }, route_gen)
                    .map_err(Into::into)
            });
            if let Some(cb) = on_done {
                cb(res);
            }
        }
        ViewerQueueItem::Type {
            info,
            text,
            route_gen,
            on_done,
        } => {
            let res = as_user(|| {
                hub::perform_at_generation(&info, &PhoneAction::Type(text), route_gen)
                    .map(|_| ())
                    .map_err(Into::into)
            });
            if let Some(cb) = on_done {
                cb(res);
            }
        }
        ViewerQueueItem::Job(task) | ViewerQueueItem::Teardown(task) => as_user(task),
    }
}

fn viewer_input_worker(phone_id: &str) -> Result<Arc<ViewerInputWorker>, String> {
    let mut map = viewer_queues();
    if let Some(existing) = map.get(phone_id) {
        return Ok(existing.clone());
    }
    let worker = Arc::new(ViewerInputWorker {
        queue: Mutex::new(ViewerInputQueue::default()),
        ready: Condvar::new(),
    });
    let worker_bg = worker.clone();
    std::thread::Builder::new()
        .name(format!("phone-input-{phone_id}"))
        .spawn(move || {
            while let Some(item) = next_item(&worker_bg) {
                run_item(item);
            }
        })
        .map_err(|err| {
            tracing::warn!("phone: failed to spawn input worker for {phone_id}: {err}");
            format!("failed to start phone input worker: {err}")
        })?;
    map.insert(phone_id.to_string(), worker.clone());
    Ok(worker)
}

/// Queue a Viewer input job onto a dedicated FIFO worker thread per phone so
/// mouse down/drag/up, scroll events, and keystrokes always execute in strict
/// order without spawning competing threads. The input is the user's own
/// (`as_user`).
pub(crate) fn enqueue_viewer_job(phone_id: &str, job: impl FnOnce() + Send + 'static) {
    cancel_pending_swipe_scroll(phone_id);
    let worker = match viewer_input_worker(phone_id) {
        Ok(w) => w,
        Err(err) => {
            tracing::warn!("phone: dropping viewer input job for {phone_id}: {err}");
            return;
        }
    };
    worker.queue().push_job(Box::new(job));
    worker.ready.notify_one();
}

/// Queue a transport teardown job on the phone's existing FIFO worker so
/// already-queued lifts run before teardown and input cancellation never drops
/// cleanup. When no worker exists (already stopped or never created), run
/// `job` immediately without spawning a replacement worker thread.
pub(crate) fn enqueue_viewer_teardown(phone_id: &str, job: impl FnOnce() + Send + 'static) {
    cancel_pending_swipe_scroll(phone_id);
    let existing = viewer_queues().get(phone_id).cloned();
    if let Some(worker) = existing {
        worker.queue().push_teardown(Box::new(job));
        worker.ready.notify_one();
    } else {
        as_user(job);
    }
}

/// Queue a Viewer `PointerDrag` onto the per-phone FIFO worker, coalescing
/// consecutive queued drags to the latest coordinate while preserving strict
/// ordering with `PointerDown` and `PointerUp`.
pub(crate) fn enqueue_viewer_drag(
    info: PhoneInfo,
    x: f64,
    y: f64,
    on_done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    cancel_pending_swipe_scroll(&info.id);
    let worker = match viewer_input_worker(&info.id) {
        Ok(w) => w,
        Err(err) => {
            on_done(Err(err));
            return;
        }
    };
    worker
        .queue()
        .push_drag(info, x, y, Some(Box::new(on_done)));
    worker.ready.notify_one();
}

/// Queue a Viewer `PhoneAction::Type` onto the per-phone FIFO worker, batching
/// consecutive typing events into a single `Type` call.
pub(crate) fn enqueue_viewer_type(
    info: PhoneInfo,
    text: String,
    on_done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    cancel_pending_swipe_scroll(&info.id);
    let worker = match viewer_input_worker(&info.id) {
        Ok(w) => w,
        Err(err) => {
            on_done(Err(err));
            return;
        }
    };
    worker
        .queue()
        .push_type(info, text, Some(Box::new(on_done)));
    worker.ready.notify_one();
}
