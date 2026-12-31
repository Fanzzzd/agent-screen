//! Per-phone Viewer input and scroll workers, reaped cleanly on disconnect.
//!
//! Owns:
//! - Per-phone FIFO pointer/type/action worker threads ([`queue`])
//! - Per-phone coalescing scroll worker threads ([`scroll`], [`scroll_queue`]),
//!   including swipe-wheel scaling, debouncing, and momentum filtering for
//!   `WheelMode::Swipe` routes, keeping `ui/viewer/` free of backend wheel
//!   scaling math.
//!
//! Every route goes through the hub; a held press on a window-backed phone
//! is lifted through `hub::lift_held_press` on the phone's FIFO.

mod queue;
mod scroll;
mod scroll_queue;
#[cfg(test)]
mod tests;

pub(crate) use queue::{
    enqueue_viewer_drag, enqueue_viewer_job, enqueue_viewer_teardown, enqueue_viewer_type,
};
pub(crate) use scroll::enqueue_viewer_scroll;

use super::hub;
use agent_screen_model::phone::PhoneId;

type InputDone = Box<dyn FnOnce(Result<(), String>) + Send>;

/// Clear active Viewer scroll gestures and lift any held press for `phone_id`
/// while the phone remains connected.
pub(crate) fn release_for_phone(phone_id: &str) {
    scroll::release(phone_id);
    let existing_worker = queue::viewer_queues().get(phone_id).cloned();
    if let Some(worker) = existing_worker {
        let pid = phone_id.to_string();
        worker
            .queue()
            .push_job(Box::new(move || hub::lift_held_press(&pid)));
        worker.ready.notify_one();
    }
}

/// Drop queued Viewer pointer, typing, and scroll input for `phone_id` while
/// leaving queued transport teardown jobs intact.
pub(crate) fn cancel_pending_input(phone_id: &str) {
    scroll::release(phone_id);
    let existing_worker = queue::viewer_queues().get(phone_id).cloned();
    if let Some(worker) = existing_worker {
        worker.queue().cancel_pending_input();
    }
}

/// Tear down and reap both Viewer worker threads (pointer FIFO and scroll) for
/// a disconnected or removed phone so worker threads never leak across
/// plug/unplug cycles.
pub(crate) fn stop_for_phone(phone_id: &str) {
    scroll::stop(phone_id);
    let removed = queue::viewer_queues().remove(phone_id);
    if let Some(worker) = removed {
        let pid = phone_id.to_string();
        {
            let mut guard = worker.queue();
            guard.cancel_pending_input();
            guard.push_teardown(Box::new(move || hub::lift_held_press(&pid)));
            guard.shutdown = true;
        }
        worker.ready.notify_all();
    }
}

/// Stop every active Viewer worker thread on app shutdown.
pub(crate) fn shutdown_all() {
    let scroll_ids: Vec<PhoneId> = scroll::scroll_workers().keys().cloned().collect();
    let input_ids: Vec<PhoneId> = queue::viewer_queues().keys().cloned().collect();
    for id in scroll_ids.iter().chain(&input_ids) {
        stop_for_phone(id);
    }
}
