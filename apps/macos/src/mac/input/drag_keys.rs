//! Keeps the user's keyboard theirs while a background drag runs. An app
//! that opens a system drag session takes key focus for it: `WindowServer`
//! tells the app in front that it lost the keyboard, which closes its
//! popovers, and sends the user's keys to the dragging app until the
//! session ends, tens of milliseconds later. A tap on the front app drops
//! the notice, and `drag_session` holds the keys typed meanwhile.

use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// The notices of losing and regaining key focus: their type, subtypes and
/// the field with the taker's pid.
const NOTICE: u32 = 21;
const LOST: i64 = 0x4000;
const REGAINED: i64 = 0x8000;
const SUBTYPE: CGEventField = CGEventField(64);
const TAKER: CGEventField = CGEventField(73);

struct Watch {
    /// The app that drags.
    taker: i32,
    /// The front app wasn't told that it lost key focus.
    untold: AtomicBool,
    done: AtomicBool,
}

/// The user's keyboard, kept until this drops.
pub(super) struct KeptKeys(Arc<Watch>);

impl Drop for KeptKeys {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::Release);
    }
}

impl KeptKeys {
    /// Watch the app in front for `taker`'s drag. None when `taker` is in
    /// front itself, or the tap can't be made: the drag still runs.
    pub(super) fn during_drag_of(taker: i32) -> Option<Self> {
        let front = Some(super::server_front())
            .filter(|&pid| pid > 0 && pid != taker && pid != crate::num::own_pid())?;
        let watch = Arc::new(Watch {
            taker,
            untold: AtomicBool::new(false),
            done: AtomicBool::new(false),
        });
        let (ready, made) = mpsc::sync_channel(1);
        let seen_by = Arc::clone(&watch);
        std::thread::Builder::new()
            .name("drag-keys".into())
            .spawn(move || run(front, &seen_by, &ready))
            .ok()?;
        let kept = Self(watch);
        if made.recv_timeout(Duration::from_millis(100)) != Ok(true) {
            tracing::debug!("input: no tap on pid {front} for a drag of pid {taker}");
            return None;
        }
        Some(kept)
    }
}

fn run(front: i32, watch: &Arc<Watch>, ready: &mpsc::SyncSender<bool>) {
    // SAFETY: `seen` matches `CGEventTapCallBack`, and `watch` outlives the tap: this thread invalidates it before it returns.
    let tap = unsafe {
        CGEvent::tap_create_for_pid(
            front,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            1 << NOTICE,
            Some(seen),
            Arc::as_ptr(watch).cast_mut().cast(),
        )
    };
    let source = tap
        .as_ref()
        .and_then(|tap| CFMachPort::new_run_loop_source(None, Some(tap), 0));
    let (Some(tap), Some(source), Some(run_loop)) = (tap, source, CFRunLoop::current()) else {
        ready.send(false).ok();
        return;
    };
    // SAFETY: `kCFRunLoopDefaultMode` is a process-lifetime CoreFoundation constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);
    ready.send(true).ok();
    while !watch.done.load(Ordering::Acquire) {
        CFRunLoop::run_in_mode(mode, 0.05, false);
    }
    tap.invalidate();
}

unsafe extern "C-unwind" fn seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    watch: *mut std::ffi::c_void,
) -> *mut CGEvent {
    // SAFETY: CoreGraphics hands a live event for this call, and `watch` is the `Watch` that `run` keeps while the tap exists.
    let (cg, watch) = unsafe { (event.as_ref(), &*watch.cast::<Watch>()) };
    let read = |field| CGEvent::integer_value_field(Some(cg), field);
    let drop = kind.0 == NOTICE
        && match read(SUBTYPE) {
            LOST if read(TAKER) == i64::from(watch.taker) => {
                watch.untold.store(true, Ordering::Release);
                true
            }
            REGAINED => watch.untold.swap(false, Ordering::AcqRel),
            _ => false,
        };
    if drop {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}
