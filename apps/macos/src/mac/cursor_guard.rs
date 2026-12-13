//! Active + fallback cursor guard for Agent Screen Hidden Displays.
//!
//! Keeps the user's pointer off every virtual display this instance owns
//! (active Agent Displays, Review Displays, Transit Display, Spares, retiring
//! displays, fillers, and displays mid-creation/removal via `display::is_ours`)
//! without polling the main thread, while ignoring AeroSpace's closet and other
//! instances' virtual displays so instances never fight each other's Input
//! Loans or save a Hidden Display as `last_good`:
//! - Once Accessibility is granted, a `ListenOnly` HID event tap observes mouse
//!   motion/drag events, tracks `last_good` on physical User Displays, and
//!   immediately wakes the dedicated worker thread when the pointer enters a
//!   guarded display. Because the tap is `ListenOnly`, it never rewrites or
//!   drops user drags, Private Press events, or Input Loan events. Registration
//!   still completes synchronously before `viewer_input::install_private_press`
//!   so Private Press stays strictly first at the HID tap head (ADR 0014).
//! - The dedicated worker thread runs immediately on tap wakes and at a 33 ms
//!   fallback cadence while any guarded display is online (catching programmatic
//!   warps such as AeroSpace's `CGWarpMouseCursorPosition` or `move-mouse`, and
//!   working even without Accessibility or while the main run loop stalls).
//!   Before warping, the worker re-reads live CoreGraphics display bounds and
//!   cursor coordinates inside `real_input::with_cursor_guard_turn` and verifies
//!   no display reconfiguration intervened, then sleeps with zero wakeups when
//!   no guarded display is online.

use std::collections::HashSet;
use std::ptr::NonNull;
use std::sync::{Condvar, LazyLock, Mutex, Once, OnceLock, mpsc};
use std::time::{Duration, Instant};

use agent_screen_model::cursor_guard::{Decision, GuardDisplay, GuardLayout, classify_display};
use agent_screen_model::model::DisplayId;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CGPoint, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGEvent, CGEventField, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
    CGWarpMouseCursorPosition,
};

use super::cg::{self, DisplayChangeState};

const POLL_INTERVAL: Duration = Duration::from_millis(33);
/// Maximum time to pause layout refreshes after `kCGDisplayBeginConfigurationFlag`
/// if macOS aborts a configuration without sending a completion callback.
const RECONFIG_TIMEOUT: Duration = Duration::from_millis(500);

struct GuardTap(CFRetained<CFMachPort>);
// SAFETY: `CFMachPort` is thread-safe for `CGEvent::tap_enable`. Retained for
// the lifetime of the app.
unsafe impl Send for GuardTap {}
// SAFETY: see `Send`; the port is only enabled through thread-safe CoreGraphics
// calls and never mutated.
unsafe impl Sync for GuardTap {}

static TAP: OnceLock<GuardTap> = OnceLock::new();

#[derive(Default)]
struct GuardState {
    owned_virtual: Vec<DisplayId>,
    layout: GuardLayout,
    layout_generation: u64,
    layout_valid: bool,
    /// `(generation, started_at)` of the active `kCGDisplayBeginConfigurationFlag`.
    reconfiguring: Option<(u64, Instant)>,
    dirty: bool,
    last_good: Option<(f64, f64)>,
    pending_warp: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReconfigAction {
    Proceed,
    Wait(Duration),
    ClearStale(u64),
}

impl GuardState {
    fn tap_ready(&self, current: DisplayChangeState) -> bool {
        self.layout_valid
            && !self.dirty
            && self.reconfiguring.is_none()
            && !current.reconfiguring
            && self.layout_generation == current.generation
            && self.layout.is_active()
    }

    fn apply_refresh(
        &mut self,
        layout: GuardLayout,
        before: DisplayChangeState,
        after: DisplayChangeState,
    ) -> bool {
        if before.reconfiguring
            || after.reconfiguring
            || after.generation != before.generation
            || self.dirty
            || self.reconfiguring.is_some()
        {
            self.layout_valid = false;
            self.dirty = true;
            return false;
        }
        self.layout = layout;
        self.layout_generation = before.generation;
        self.layout_valid = true;
        if !self.layout.is_active() {
            self.pending_warp = false;
        }
        true
    }

    fn on_displays_changed(&mut self, change: DisplayChangeState, now: Instant) {
        self.dirty = true;
        self.layout_valid = false;
        self.pending_warp = false;
        self.reconfiguring = change.reconfiguring.then_some((change.generation, now));
    }

    /// Decide whether to wait for an active reconfiguration, clear a timed-out
    /// tracked generation, or proceed to refresh. Restarts the timer whenever a
    /// newer begin generation arrives before the old deadline expires.
    fn reconfig_action(&mut self, current: DisplayChangeState, now: Instant) -> ReconfigAction {
        if let Some((tracked_gen, since)) = self.reconfiguring {
            if current.reconfiguring && current.generation != tracked_gen {
                self.reconfiguring = Some((current.generation, now));
                return ReconfigAction::Wait(RECONFIG_TIMEOUT);
            }
            if !current.reconfiguring {
                self.reconfiguring = None;
                self.dirty = true;
                return ReconfigAction::Proceed;
            }
            let elapsed = now.saturating_duration_since(since);
            if elapsed < RECONFIG_TIMEOUT {
                return ReconfigAction::Wait(RECONFIG_TIMEOUT.saturating_sub(elapsed));
            }
            self.reconfiguring = None;
            self.dirty = true;
            return ReconfigAction::ClearStale(tracked_gen);
        }
        if current.reconfiguring {
            self.reconfiguring = Some((current.generation, now));
            return ReconfigAction::Wait(RECONFIG_TIMEOUT);
        }
        ReconfigAction::Proceed
    }

    fn can_sleep_idle(&self, current: DisplayChangeState) -> bool {
        !self.dirty
            && self.reconfiguring.is_none()
            && !current.reconfiguring
            && self.layout_generation == current.generation
    }
}

struct Shared {
    state: Mutex<GuardState>,
    wake: Condvar,
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    state: Mutex::new(GuardState {
        dirty: true,
        ..Default::default()
    }),
    wake: Condvar::new(),
});

/// Signals `install_tap` once tap creation either succeeded or failed on the
/// tap thread, before entering `CFRunLoop::run`.
struct SignalOnDrop(Option<mpsc::SyncSender<()>>);

impl SignalOnDrop {
    fn signal(&mut self) {
        if let Some(tx) = self.0.take() {
            // The installer stops waiting once it gives up; nobody then needs this.
            tx.send(()).ok();
        }
    }
}

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        self.signal();
    }
}

/// Start the off-main-thread cursor-guard worker, once.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("cursor-guard".into())
            .spawn(worker_loop);
        if let Err(error) = spawned {
            log::warn!("cursor guard: worker unavailable: {error}");
        }
    });
}

/// Install the `ListenOnly` HID motion/drag tap, once Accessibility is trusted.
/// Waits until registration succeeds or fails before returning so
/// `viewer_input::install_private_press` installed right after runs strictly
/// ahead of this tap (ADR 0014).
pub(crate) fn install_tap() {
    static INSTALLED: Once = Once::new();
    if std::env::var("AGENTSCREEN_NO_CURSOR_GUARD_TAP").as_deref() == Ok("1") {
        log::info!("cursor guard: tap off (AGENTSCREEN_NO_CURSOR_GUARD_TAP)");
        return;
    }
    INSTALLED.call_once(|| {
        let kinds = [
            CGEventType::MouseMoved,
            CGEventType::LeftMouseDragged,
            CGEventType::RightMouseDragged,
            CGEventType::OtherMouseDragged,
        ];
        let mask = kinds
            .iter()
            .fold(0_u64, |mask, kind| mask | (1_u64 << kind.0));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
        let spawned = std::thread::Builder::new()
            .name("cursor-guard-tap".into())
            .spawn(move || {
                let mut ready = SignalOnDrop(Some(ready_tx));
                // SAFETY: `cursor_event_seen` has the callback signature `CGEventTapCallBack`
                // wants and only reads the event it is handed. The user-info pointer is null
                // because the callback ignores it.
                let Some(tap) = (unsafe {
                    CGEvent::tap_create(
                        CGEventTapLocation::HIDEventTap,
                        CGEventTapPlacement::HeadInsertEventTap,
                        CGEventTapOptions::ListenOnly,
                        mask,
                        Some(cursor_event_seen),
                        std::ptr::null_mut(),
                    )
                }) else {
                    log::warn!("cursor guard: HID tap unavailable; using fallback poll only");
                    return;
                };
                let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                    return;
                };
                let Some(run_loop) = CFRunLoop::current() else {
                    return;
                };
                // SAFETY: `kCFRunLoopDefaultMode` is a process-lifetime CoreFoundation
                // constant, only read here.
                run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
                CGEvent::tap_enable(&tap, true);
                if TAP.set(GuardTap(tap)).is_err() {
                    log::warn!("cursor guard: a tap was already installed");
                }
                ready.signal();
                CFRunLoop::run();
            });
        match spawned {
            Ok(_) => {
                if ready_rx.recv().is_err() {
                    log::warn!("cursor guard: the tap thread ended before it reported");
                }
            }
            Err(error) => {
                log::warn!("cursor guard: HID tap unavailable: {error}");
            }
        }
    });
}

/// Publish this instance's virtual display ids (live Agent Displays, Spares,
/// retiring displays, and fillers) and wake the worker if the list changed.
pub(crate) fn set_owned_virtual_ids(ids: Vec<DisplayId>) {
    let mut state = SHARED
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.owned_virtual == ids {
        return;
    }
    state.owned_virtual = ids;
    state.dirty = true;
    state.layout_valid = false;
    drop(state);
    SHARED.wake.notify_one();
}

/// CoreGraphics reported a display reconfiguration (`state.reconfiguring` is
/// `true` on `kCGDisplayBeginConfigurationFlag`, `false` on completion).
pub(crate) fn notify_displays_changed(change: DisplayChangeState) {
    let mut state = SHARED
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.on_displays_changed(change, Instant::now());
    drop(state);
    SHARED.wake.notify_one();
}

/// Build the current guard layout outside `SHARED.state`.
/// Uses `display::is_ours` in addition to `owned_virtual` and `filler_ids` so
/// displays are owned from creation (before Core publishes them) through
/// WindowServer removal (after Core drops them).
fn read_layout(owned_virtual: &[DisplayId]) -> GuardLayout {
    let main = cg::main_display();
    let fillers = super::display::filler_ids();
    let is_owned =
        |id| super::display::is_ours(id) || owned_virtual.contains(&id) || fillers.contains(&id);
    let mut seen = HashSet::new();
    let mut displays = Vec::new();

    for id in cg::active_displays() {
        seen.insert(id);
        let role = classify_display(
            cg::is_agent_screen(id),
            cg::is_closet(id),
            is_owned(id),
            false,
        );
        displays.push(GuardDisplay {
            id,
            bounds: cg::display_bounds(id),
            role,
        });
    }

    // Cover any newly created or transitioning virtual display that is online
    // before CoreGraphics adds it to the active list.
    for &id in owned_virtual.iter().chain(fillers.iter()) {
        if seen.insert(id) && cg::is_online(id) && !cg::is_closet(id) {
            displays.push(GuardDisplay {
                id,
                bounds: cg::display_bounds(id),
                role: classify_display(true, false, true, false),
            });
        }
    }

    GuardLayout::from_displays(&displays, Some(main))
}

/// Runs on the cursor-guard `ListenOnly` HID tap thread. Never rewrites events,
/// does zero CoreGraphics IPC, and never blocks on any lock.
unsafe extern "C-unwind" fn cursor_event_seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut CGEvent {
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        log::warn!("cursor guard: HID tap disabled ({kind:?}); enabling it again");
        if let Some(tap) = TAP.get() {
            CGEvent::tap_enable(&tap.0, true);
        }
        return event.as_ptr();
    }
    // SAFETY: CoreGraphics hands the callback a non-null pointer to an event that
    // stays alive and unaliased for the duration of the callback.
    let cg_event = unsafe { event.as_ref() };
    if CGEvent::integer_value_field(Some(cg_event), CGEventField::EventSourceUserData)
        == super::real_input::TAG
    {
        return event.as_ptr();
    }
    let loc = CGEvent::location(Some(cg_event));
    let at = (loc.x, loc.y);
    let mut wake_worker = false;
    let _ = super::real_input::try_cursor_guard_turn(|| {
        let Ok(mut state) = SHARED.state.try_lock() else {
            return;
        };
        if !state.tap_ready(cg::display_change_state()) {
            return;
        }
        match state.layout.decide(at, state.last_good) {
            Decision::Keep { last_good } => {
                state.last_good = Some(last_good);
            }
            Decision::Ignore => {}
            Decision::PullBack { .. } => {
                state.pending_warp = true;
                wake_worker = true;
            }
        }
    });
    if wake_worker {
        SHARED.wake.notify_one();
    }
    event.as_ptr()
}

fn worker_loop() {
    loop {
        let refresh = {
            let mut state = SHARED
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut change_before = cg::display_change_state();
            match state.reconfig_action(change_before, Instant::now()) {
                ReconfigAction::Wait(remaining) => {
                    drop(
                        SHARED
                            .wake
                            .wait_timeout(state, remaining)
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                    );
                    continue;
                }
                ReconfigAction::ClearStale(tracked_gen) => {
                    let _ = cg::clear_stale_reconfiguring(tracked_gen);
                    change_before = cg::display_change_state();
                    if change_before.reconfiguring {
                        continue;
                    }
                }
                ReconfigAction::Proceed => {}
            }
            // While active, also refresh live CoreGraphics bounds off the main
            // thread so external display changes are picked up even if the main
            // run loop stalls before delivering CGDisplayReconfigurationCallback.
            if state.dirty
                || !state.layout_valid
                || state.layout_generation != change_before.generation
                || state.layout.is_active()
            {
                state.dirty = false;
                Some((change_before, state.owned_virtual.clone()))
            } else {
                None
            }
        };
        if let Some((before, owned)) = refresh {
            let layout = read_layout(&owned);
            let after = cg::display_change_state();
            let mut state = SHARED
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.apply_refresh(layout, before, after) {
                continue;
            }
        }

        let (layout, owned, layout_generation, last_good, from_tap) = {
            let mut state = SHARED
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.layout_valid || state.dirty || state.reconfiguring.is_some() {
                continue;
            }
            if !state.layout.is_active() {
                // Clear any stale tap wake before sleeping with zero timer wakeups.
                state.pending_warp = false;
                while state.can_sleep_idle(cg::display_change_state()) {
                    state = SHARED
                        .wake
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                continue;
            }
            let from_tap = std::mem::take(&mut state.pending_warp);
            (
                state.layout.clone(),
                state.owned_virtual.clone(),
                state.layout_generation,
                state.last_good,
                from_tap,
            )
        };

        if let Some(updated_good) =
            check_and_pull_back(&layout, &owned, layout_generation, last_good, from_tap)
        {
            let mut state = SHARED
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.layout_valid
                && state.layout_generation == layout_generation
                && !state.pending_warp
            {
                state.last_good = Some(updated_good);
            }
        }

        let state = SHARED
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.can_sleep_idle(cg::display_change_state()) && !state.pending_warp {
            drop(
                SHARED
                    .wake
                    .wait_timeout(state, POLL_INTERVAL)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
    }
}

fn geometry_unchanged(
    expected_layout: &GuardLayout,
    live_layout: &GuardLayout,
    expected_generation: u64,
    current: DisplayChangeState,
) -> bool {
    !current.reconfiguring
        && current.generation == expected_generation
        && live_layout == expected_layout
}

/// Read the live cursor position off the main thread and warp it back onto a
/// physical User Display if it is currently on a guarded Hidden Display.
/// Serializes warps against `real_input` pointer ownership, refreshes live
/// CoreGraphics bounds before reading the live cursor (so a user returning to a
/// visible screen during `read_layout` is never jerked back), and validates one
/// atomic `(generation, reconfiguring)` snapshot immediately before warping.
fn check_and_pull_back(
    layout: &GuardLayout,
    owned_virtual: &[DisplayId],
    layout_generation: u64,
    last_good: Option<(f64, f64)>,
    from_tap: bool,
) -> Option<(f64, f64)> {
    let initial = cg::display_change_state();
    if super::real_input::in_use()
        || initial.reconfiguring
        || initial.generation != layout_generation
    {
        return None;
    }
    let event = CGEvent::new(None)?;
    let loc = CGEvent::location(Some(&event));
    let at = (loc.x, loc.y);
    match layout.decide(at, last_good) {
        Decision::Keep { last_good } => Some(last_good),
        Decision::Ignore => None,
        Decision::PullBack { .. } => super::real_input::with_cursor_guard_turn(|| {
            // Refresh live bounds BEFORE reading the live cursor so a user who
            // moved back onto a visible screen during `read_layout` is observed
            // on the visible screen and never warped.
            let live_layout = read_layout(owned_virtual);
            let live_event = CGEvent::new(None)?;
            let live_loc = CGEvent::location(Some(&live_event));
            let live_at = (live_loc.x, live_loc.y);
            let current = cg::display_change_state();
            if !geometry_unchanged(layout, &live_layout, layout_generation, current) {
                return None;
            }
            match live_layout.decide(live_at, last_good) {
                Decision::Keep { last_good } => Some(last_good),
                Decision::Ignore => None,
                Decision::PullBack { to } => {
                    let final_state = cg::display_change_state();
                    if final_state.reconfiguring || final_state.generation != layout_generation {
                        return None;
                    }
                    CGWarpMouseCursorPosition(CGPoint::new(to.0, to.1));
                    CGAssociateMouseAndMouseCursorPosition(true);
                    log::debug!("cursor pulled back from {live_at:?} to {to:?} (tap={from_tap})");
                    Some(to)
                }
            }
        })
        .flatten(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::cursor_guard::GuardRole;
    use agent_screen_model::model::Rect;

    fn change(generation: u64, reconfiguring: bool) -> DisplayChangeState {
        DisplayChangeState {
            generation,
            reconfiguring,
        }
    }

    fn active_layout() -> GuardLayout {
        GuardLayout::from_displays(
            &[
                GuardDisplay {
                    id: 1,
                    bounds: Rect::new(0.0, 0.0, 1728.0, 1117.0),
                    role: GuardRole::User,
                },
                GuardDisplay {
                    id: 2301,
                    bounds: Rect::new(-1280.0, -800.0, 1280.0, 800.0),
                    role: GuardRole::Guarded,
                },
            ],
            Some(1),
        )
    }

    fn user_only_layout() -> GuardLayout {
        GuardLayout::from_displays(
            &[GuardDisplay {
                id: 1,
                bounds: Rect::new(0.0, 0.0, 1728.0, 1117.0),
                role: GuardRole::User,
            }],
            Some(1),
        )
    }

    #[test]
    fn disappearing_last_guarded_display_clears_pending_warp_and_sleeps_idle() {
        let mut state = GuardState {
            pending_warp: true,
            ..Default::default()
        };
        assert!(state.apply_refresh(user_only_layout(), change(5, false), change(5, false)));
        assert!(!state.pending_warp);
        assert!(state.can_sleep_idle(change(5, false)));
        assert!(!state.tap_ready(change(5, false)));
    }

    #[test]
    fn superseded_or_reconfiguring_geometry_disables_tap_and_rejects_snapshot() {
        let mut state = GuardState::default();
        assert!(state.apply_refresh(active_layout(), change(10, false), change(10, false)));
        assert!(state.tap_ready(change(10, false)));
        // Advancing generation or entering reconfiguring immediately disables tap.
        assert!(!state.tap_ready(change(11, false)));
        assert!(!state.tap_ready(change(10, true)));

        // Begin reconfiguration clears pending_warp and invalidates layout.
        state.pending_warp = true;
        state.on_displays_changed(change(11, true), Instant::now());
        assert!(!state.layout_valid);
        assert!(!state.pending_warp);
        assert!(!state.tap_ready(change(11, true)));
        assert!(!state.apply_refresh(active_layout(), change(11, false), change(11, false)));

        // Completion clears reconfiguring; snapshot superseded during refresh is rejected.
        state.on_displays_changed(change(12, false), Instant::now());
        state.dirty = false;
        assert!(!state.apply_refresh(active_layout(), change(11, false), change(12, false)));
        assert!(!state.layout_valid);
        assert!(state.dirty);

        // Fresh non-superseded snapshot re-enables tap.
        state.dirty = false;
        assert!(state.apply_refresh(active_layout(), change(12, false), change(12, false)));
        assert!(state.tap_ready(change(12, false)));
    }

    #[test]
    fn reconfig_timeout_clears_only_the_tracked_generation_and_restarts_on_new_begin() {
        let mut state = GuardState::default();
        let t0 = Instant::now();
        state.on_displays_changed(change(20, true), t0);

        // Before deadline: wait remaining time.
        assert_eq!(
            state.reconfig_action(change(20, true), t0 + Duration::from_millis(200)),
            ReconfigAction::Wait(Duration::from_millis(300))
        );

        // New begin generation (21) arrives right at/past old deadline before notify updates state:
        // must restart the wait for generation 21 instead of clearing it with gen 20's expired timer.
        let t_late = t0 + RECONFIG_TIMEOUT + Duration::from_millis(10);
        assert_eq!(
            state.reconfig_action(change(21, true), t_late),
            ReconfigAction::Wait(RECONFIG_TIMEOUT)
        );
        assert_eq!(state.reconfiguring, Some((21, t_late)));

        // Once generation 21 itself times out without completion, clear only generation 21.
        assert_eq!(
            state.reconfig_action(change(21, true), t_late + RECONFIG_TIMEOUT),
            ReconfigAction::ClearStale(21)
        );
        assert_eq!(state.reconfiguring, None);
        assert!(state.dirty);
    }

    #[test]
    fn warp_recheck_rejects_live_layout_drift_or_late_generation_bump() {
        let expected = active_layout();
        let drifted = user_only_layout();
        assert!(geometry_unchanged(
            &expected,
            &expected,
            7,
            change(7, false)
        ));
        // Main run loop stalled (generation unchanged), but live CG bounds drifted.
        assert!(!geometry_unchanged(
            &expected,
            &drifted,
            7,
            change(7, false)
        ));
        // Callback arrived during live reads.
        assert!(!geometry_unchanged(
            &expected,
            &expected,
            7,
            change(8, false)
        ));
        // Reconfiguration in flight in the atomic snapshot.
        assert!(!geometry_unchanged(
            &expected,
            &expected,
            7,
            change(7, true)
        ));
    }

    #[test]
    fn cursor_guard_turns_stand_down_while_input_loan_armed() {
        crate::mac::real_input::arm(false);
        assert_eq!(
            crate::mac::real_input::with_cursor_guard_turn(|| 42),
            Some(42)
        );
        assert_eq!(
            crate::mac::real_input::try_cursor_guard_turn(|| 42),
            Some(42)
        );
        crate::mac::real_input::arm(true);
        assert_eq!(crate::mac::real_input::with_cursor_guard_turn(|| 42), None);
        assert_eq!(crate::mac::real_input::try_cursor_guard_turn(|| 42), None);
        crate::mac::real_input::arm(false);
        assert_eq!(
            crate::mac::real_input::with_cursor_guard_turn(|| 42),
            Some(42)
        );
        assert_eq!(
            crate::mac::real_input::try_cursor_guard_turn(|| 42),
            Some(42)
        );
    }
}
