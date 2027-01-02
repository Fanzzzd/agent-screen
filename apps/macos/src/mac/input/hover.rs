//! Hover in a background `AppKit` window. `AppKit` reads posted moves for its
//! tracking areas only once `WindowServer` reported that the
//! pointer entered the window's tracking region, which it does for the
//! user's pointer alone. This module sends that report to the app itself.
//!
//! No call returns another process's region id. A process takes its ids in a
//! block as it starts, so they lie between a reading of the counter from
//! before the process started and one from now, and `AppKit` ignores a report
//! about any other region.

use super::focus::WakeOutcome;
use super::mouse::PointerSource;
use super::routing::Hit;
use super::stamping::{deliver_guarded, key_event, post_now_if, stamp_time};
use super::worker::Worker;
use super::{Button, SSEventSetIntegerField, SSPostEventToPid};
use crate::mac::app::process_start;
use crate::mac::{app_turn, cg, devtools};
use crate::model::WindowTarget;
use agent_screen_model::app_turn::What;
use agent_screen_model::devtools::Engine;
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventType};
use parking_lot::Mutex;
use std::cell::Cell;
use std::ops::Range;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

unsafe extern "C" {
    fn SSNextTrackingRegion() -> u64;
}

/// `NX_MOUSEENTERED`.
const ENTERED: CGEventType = CGEventType(8);
const REGION_FIELD: u32 = 61;

/// The most reports one hover sends, about 0.2 s of posting: the blocks of
/// ten processes.
const MOST: u64 = 10_000;
/// The most readings kept, one per launch and hover: weeks of them, as an app
/// can be hovered only while one from before its start is kept.
const READINGS: usize = 4096;

/// When a view changes under a hover, `AppKit` looks for the real pointer and
/// ends the hover about 12 ms later. The move is sent again after that, then
/// often enough to hold a menu that hides a moment after the pointer leaves.
const SETTLED: Duration = Duration::from_millis(40);
const AGAIN: Duration = Duration::from_millis(150);
/// The key code of no key.
const NO_KEY: u16 = 0xFF;
/// How long a hover outlasts its call: an agent's next step comes sooner.
const HELD: Duration = Duration::from_secs(30);

/// The counter over time: microseconds since 1970, and the next id then.
static COUNTER: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Read the counter, so apps that start from now on can be hovered.
pub(crate) fn note_regions() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_micros()).unwrap_or(0));
    // SAFETY: takes nothing; the native side checks SkyLight's symbols.
    let next = unsafe { SSNextTrackingRegion() };
    if next == 0 {
        return;
    }
    let mut counter = COUNTER.lock();
    if counter.len() == READINGS {
        counter.remove(0);
    }
    counter.push((now, next));
}

/// The ids a process that started at `started` may have, the likeliest first.
fn regions_since(counter: &[(u64, u64)], started: u64) -> Option<Range<u64>> {
    let (_, from) = *counter.iter().rev().find(|(at, _)| *at <= started)?;
    let (_, to) = *counter.last()?;
    (from < to).then(|| from..to.min(from + MOST))
}

/// An agent's pointer resting in a window.
pub(super) struct Hover {
    window: WindowTarget,
    pub(super) at: (f64, f64),
    flags: CGEventFlags,
    source: super::forwarder::AgentStop,
    pub(super) next: Instant,
    until: Instant,
}

impl Worker {
    /// Tell `hit`'s app that the pointer entered its window. False when the
    /// app draws web pages, which hover without it, or started before the
    /// first reading.
    pub(super) fn enter_window(&mut self, hit: Hit, source: PointerSource<'_>) -> bool {
        let window = hit.target;
        if self.hover.as_ref().is_some_and(|h| h.window == window) {
            return true;
        }
        if !matches!(devtools::engine(window.pid), Some(Engine::WebKit)) {
            return false;
        }
        note_regions();
        let Some(regions) = process_start(window.pid)
            .ok()
            .and_then(|started| regions_since(&COUNTER.lock(), started))
        else {
            return false;
        };
        if !app_turn::take_while(window.pid, What::Pointer, || source.allowed()) {
            return false;
        }
        // Most tracking areas follow the pointer only in an active app.
        if hit.target == hit.host
            && self.reach_hover(window, &|| !source.allowed()) != WakeOutcome::Done
        {
            return false;
        }
        let Some(event) = self.mouse_event(
            CGEventType::MouseMoved,
            hit.bounds.mid(),
            window,
            Button::Left,
            0,
            0,
            CGEventFlags::empty(),
        ) else {
            return false;
        };
        // Core Graphics makes no event of this type itself.
        CGEvent::set_type(Some(&event), ENTERED);
        stamp_time(&event);
        for region in regions {
            if !source.allowed() {
                return false;
            }
            // SAFETY: `event` is a live CGEvent owned here; the field and value are plain integers, and the native side checks SkyLight's symbols.
            let sent = unsafe {
                SSEventSetIntegerField(&event, REGION_FIELD, region.cast_signed());
                SSPostEventToPid(window.pid, &event, false)
            };
            if !sent {
                return false;
            }
        }
        true
    }

    /// Keep the pointer resting at `at` in `window` for the agent's next step.
    pub(super) fn rest_at(
        &mut self,
        window: WindowTarget,
        at: (f64, f64),
        flags: CGEventFlags,
        source: PointerSource<'_>,
    ) {
        let now = Instant::now();
        self.hover = Some(Hover {
            window,
            at,
            flags,
            source: source.0.clone().until_takeover(),
            next: now + SETTLED,
            until: now + HELD,
        });
    }

    /// Stop the tooltip the last move into `window` may open. `AppKit` would
    /// show it beside the user's pointer, on the user's screen. A key's
    /// release ends its wait until the pointer enters another area.
    pub(super) fn no_tooltip(&self, window: WindowTarget, allowed: impl FnOnce() -> bool) {
        let flags = CGEventFlags::empty();
        if let Some(event) = key_event(self.source.as_deref(), NO_KEY, false, flags, false) {
            post_now_if(&event, window.pid, false, allowed);
        }
    }

    /// Send a resting pointer's move again, or end the rest.
    pub(super) fn rest_on(&mut self) {
        let Some(mut hover) = self.hover.take() else {
            return;
        };
        let over = self.hit(hover.at, false).map(|h| h.target);
        let now = Instant::now();
        if hover.source.is_set() || now >= hover.until || over != Some(hover.window) {
            self.leave(&hover);
            return;
        }
        // A button held down moves with its own events.
        if self.posted.is_none() && self.post_move(&hover, hover.at, || !hover.source.is_set()) {
            self.no_tooltip(hover.window, || !hover.source.is_set());
        }
        hover.next = now + AGAIN;
        self.hover = Some(hover);
    }

    /// Take a resting pointer along to `to` in `window`, where the agent acted
    /// without a click: a real pointer is on what it pressed, not on what it
    /// left. The rest ends when that is another window, or one covers it.
    pub(super) fn take_rest_to(
        &mut self,
        to: (f64, f64),
        window: WindowTarget,
        allowed: impl Fn() -> bool,
    ) {
        if self.posted.is_some() {
            return;
        }
        let Some(mut hover) = self.hover.take() else {
            return;
        };
        // The press may just have opened a sheet or menu over it.
        let over = self.hit(to, true).map(|h| h.target);
        if hover.window != window || over != Some(window) || !self.post_move(&hover, to, &allowed) {
            self.leave(&hover);
            return;
        }
        self.no_tooltip(hover.window, &allowed);
        let now = Instant::now();
        hover.at = to;
        hover.next = now + SETTLED;
        hover.until = now + HELD;
        self.hover = Some(hover);
    }

    /// End a rest in any window but `next`.
    pub(super) fn leave_for(&mut self, next: Option<WindowTarget>) {
        if let Some(hover) = self.hover.take_if(|h| Some(h.window) != next) {
            self.leave(&hover);
        }
    }

    fn leave(&self, hover: &Hover) {
        if let Some(bounds) = cg::routing_window_bounds(hover.window) {
            self.post_move(hover, (bounds.x - 1.0, bounds.y - 1.0), || true);
        }
    }

    /// False when nothing went out. No call waits for this move, so a loan of
    /// the app isn't waited out.
    fn post_move(&self, hover: &Hover, at: (f64, f64), allowed: impl FnOnce() -> bool) -> bool {
        let kind = CGEventType::MouseMoved;
        let looked = Cell::new(false);
        self.mouse_event(kind, at, hover.window, Button::Left, 0, 0, hover.flags)
            .is_some_and(|event| {
                let once = || !looked.replace(true);
                deliver_guarded(&event, hover.window.pid, false, once, allowed)
            })
    }
}

#[test]
fn a_process_has_ids_from_after_the_last_reading_before_it() {
    let counter = [(10, 1_000), (20, 2_000), (30, 5_000)];
    assert_eq!(regions_since(&counter, 25), Some(2_000..5_000));
    assert_eq!(regions_since(&counter, 20), Some(2_000..5_000));
    // It runs since before the first reading.
    assert_eq!(regions_since(&counter, 9), None);
    // Nothing read since it started.
    assert_eq!(regions_since(&counter, 30), None);
    let busy = [(10, 1_000), (20, 1_000_000)];
    assert_eq!(regions_since(&busy, 15), Some(1_000..1_000 + MOST));
}
