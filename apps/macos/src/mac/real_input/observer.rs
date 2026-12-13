#[cfg(test)]
use super::buttons::default_button_number;
use super::buttons::user_buttons_at;
use super::is_agent_screen_tag;
use crate::mac::native;
use crate::mac::native::Native;
use agent_screen_model::tap_health;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

pub(super) static ARMED: AtomicBool = AtomicBool::new(false);

pub(super) static TOUCHED: AtomicBool = AtomicBool::new(false);

/// A monotonic token representing one uninterrupted span of observer
/// watching. Any tap disable, recovery, or debug-down transition produces a
/// new token so callers comparing two tokens never miss an outage in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObserverToken(u64, u64);

#[cfg(test)]
impl ObserverToken {
    pub const fn for_test(epoch: u64) -> Self {
        Self(epoch, 0)
    }
}

/// Lock-free state for the input observer's liveness, epoch, and last
/// observed user-event timestamp.
///
/// `state` packs `watching` in bit 0 (1 = watching, 0 = down) and a strictly
/// monotonic epoch in the upper bits. `debug` packs `debug_down` in bit 0
/// (1 = forced down) and its own epoch in the upper bits.
pub(super) struct ObserverState {
    pub(super) state: AtomicU64,
    pub(super) debug: AtomicU64,
    last_us: AtomicU64,
    /// When the current continuous-watching span became active (recorded AFTER
    /// `tap_enable` succeeds and BEFORE `publish_enabled`), so `tapped_idle`
    /// has a guaranteed lower bound even before the first user event arrives.
    watching_since_us: AtomicU64,
}

impl ObserverState {
    pub(super) const fn new() -> Self {
        Self {
            state: AtomicU64::new(0),
            debug: AtomicU64::new(0),
            last_us: AtomicU64::new(0),
            watching_since_us: AtomicU64::new(0),
        }
    }

    pub(super) fn record_input(&self, at_us: u64) {
        self.last_us.fetch_max(at_us, Ordering::SeqCst);
    }

    fn debug_is_down(&self) -> bool {
        self.debug.load(Ordering::SeqCst) & 1 != 0
    }

    pub(super) fn watching(&self) -> bool {
        (self.state.load(Ordering::SeqCst) & 1 != 0) && !self.debug_is_down()
    }

    pub(super) fn token(&self) -> Option<ObserverToken> {
        loop {
            let dbg1 = self.debug.load(Ordering::SeqCst);
            if dbg1 & 1 != 0 {
                return None;
            }
            let obs = self.state.load(Ordering::SeqCst);
            if obs & 1 == 0 {
                return None;
            }
            let dbg2 = self.debug.load(Ordering::SeqCst);
            if dbg1 == dbg2 {
                return Some(ObserverToken(obs, dbg1));
            }
        }
    }

    /// Prepare to enable the observer tap. Advances `state` to a fresh even
    /// (disabled) epoch and clears `last_us` BEFORE `CGEvent::tap_enable`, so
    /// any event delivered between `tap_enable` and `publish_enabled` is kept
    /// rather than erased.
    pub(super) fn begin_enable(&self) -> u64 {
        let preparing = self
            .state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                Some((s & !1).wrapping_add(2))
            })
            .map(|prev| (prev & !1).wrapping_add(2))
            .unwrap();
        self.last_us.store(0, Ordering::SeqCst);
        preparing
    }

    /// Publish watching after `CGEvent::tap_enable` + `tap_is_enabled`. Uses
    /// CAS from `preparing` so a concurrent `disable()` is never clobbered.
    /// `enabled_at_us` is captured AFTER `tap_enable` returns so any event
    /// before enabling predates `watching_since_us` and can never inflate idle.
    pub(super) fn publish_enabled(
        &self,
        preparing: u64,
        enabled: bool,
        enabled_at_us: u64,
    ) -> bool {
        if !enabled {
            return false;
        }
        self.watching_since_us
            .store(enabled_at_us, Ordering::SeqCst);
        self.state
            .compare_exchange(preparing, preparing | 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Mark the observer disabled for `token`'s span only: a live check that
    /// found the tap off says so before the tap's thread hears of it, and a
    /// check that finishes after a recovery leaves the new span alone. True
    /// when it ended the span.
    pub(super) fn disable_span(&self, token: ObserverToken) -> bool {
        self.state
            .compare_exchange(
                token.0,
                (token.0 & !1).wrapping_add(2),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    /// Mark the observer disabled and advance its epoch.
    pub(super) fn disable(&self) {
        let _ = self
            .state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                Some((s & !1).wrapping_add(2))
            });
    }

    /// Toggle `debugAutonomy observerDown`, advancing `debug`'s epoch on
    /// every real transition and clearing `last_us` before re-enabling.
    pub(super) fn set_debug_down(&self, on: bool, at_us: u64) {
        if on {
            let _ = self
                .debug
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    (s & 1 == 0).then_some(s.wrapping_add(1))
                });
        } else if self.debug_is_down() {
            self.last_us.store(0, Ordering::SeqCst);
            self.watching_since_us.store(at_us, Ordering::SeqCst);
            let _ = self
                .debug
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    (s & 1 != 0).then_some(s.wrapping_add(1))
                });
        }
    }

    pub(super) fn idle_at(&self, now_us: u64) -> Option<f64> {
        observed_idle(self.watching(), self.last_us.load(Ordering::SeqCst), now_us)
    }

    /// Exact idle seconds for all tapped input types while the observer is
    /// watching, unaffected by Agent Screen posts.
    ///
    /// When an event has been observed (`last_us > 0`), returns the exact time
    /// since it arrived. When no event has been observed yet since the tap
    /// turned on, no tapped user input occurred in `[watching_since_us, now_us]`,
    /// so `raw_hid_secs.max(now - watching_since)` is a guaranteed safe lower
    /// bound that neither loses idle time to Agent Screen posts nor
    /// overestimates idle from before the observer started.
    pub(super) fn tapped_idle_at(&self, raw_hid_secs: f64, now_us: u64) -> Option<f64> {
        if !self.watching() {
            return None;
        }
        let last = self.last_us.load(Ordering::SeqCst);
        if last > 0 {
            return Some(now_us.saturating_sub(last) as f64 / 1e6);
        }
        let since = self.watching_since_us.load(Ordering::SeqCst);
        let watched_secs = if since > 0 {
            now_us.saturating_sub(since) as f64 / 1e6
        } else {
            0.0
        };
        Some(raw_hid_secs.max(watched_secs))
    }
}

/// A missing or disabled observer prevents real input and Keyboard Borrow.
static OBSERVER: ObserverState = ObserverState::new();

/// How many of the user's events were noted. Strictly monotonic; never resets.
static USER_INPUT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Microseconds on a monotonic clock that starts at the first call, never 0.
pub(super) fn now_us() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    (EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64)
        .max(1)
}

/// Note one event of the user's: when it came, and that it came. The
/// observer calls it for every event it sees and the armed hold for every
/// one it swallows, which the observer never sees. Lock-free, so the armed
/// hold calls it inside its `STATE` critical section.
pub fn note_user_input() {
    OBSERVER.record_input(now_us());
    USER_INPUT_SEQ.fetch_add(1, Ordering::SeqCst);
    #[cfg(test)]
    NOTED_HERE.with(|n| n.set(n.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// Notes made on this thread: tests run side by side and share the count.
    static NOTED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many events the calling test's thread noted.
#[cfg(test)]
pub fn noted_here() -> u64 {
    NOTED_HERE.with(|n| n.get())
}

/// How many of the user's events were noted so far. A Keyboard Borrow
/// compares two readings: any difference is the user's touch, whatever
/// Agent Screen posted meanwhile.
pub fn user_input_seq() -> u64 {
    USER_INPUT_SEQ.load(Ordering::SeqCst)
}

/// The observer's current continuous-watching token, or None when it is not
/// watching or its CGEventTap is currently disabled in WindowServer (even if
/// a stalled tap thread has not yet processed `TapDisabledByTimeout`).
/// Two equal tokens prove no disable or recovery occurred between the two reads.
/// Makes a WindowServer call: never on the main thread. Each answer is kept
/// for `vouched_token`.
pub fn observer_token() -> Option<ObserverToken> {
    let seq = CHECK_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let at_us = now_us();
    let token = observer_token_with(&OBSERVER, || {
        tap_port().is_some_and(|tap| CGEvent::tap_is_enabled(&tap))
    });
    HEALTH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .record(seq, token.map(|token| tap_health::Check { token, at_us }));
    token
}

/// The latest live check of the tap, made off the main thread.
static HEALTH: std::sync::Mutex<tap_health::Health<ObserverToken>> =
    std::sync::Mutex::new(tap_health::Health::new());

/// Numbers the live checks as they begin.
static CHECK_SEQ: AtomicU64 = AtomicU64::new(0);

/// The observer's current token when the latest live check vouches for it,
/// without a WindowServer call, so the main thread may ask.
pub(crate) fn vouched_observer_token() -> Option<ObserverToken> {
    vouched_check(&OBSERVER, &HEALTH, now_us()).map(|c| c.token)
}

/// The latest live check, when it vouches for the observer's current token.
pub(super) fn vouched_check(
    state: &ObserverState,
    health: &std::sync::Mutex<tap_health::Health<ObserverToken>>,
    now_us: u64,
) -> Option<tap_health::Check<ObserverToken>> {
    let current = state.token()?;
    let check = health
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .check()
        .copied();
    tap_health::vouches(check.as_ref(), &current, now_us)
        .then_some(check)
        .flatten()
}

/// Ask WindowServer about the tap every `CHECK_EVERY_MS` on a thread of
/// its own, so readers on the main thread never wait for it.
fn check_health_forever() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = thread::Builder::new()
        .name("agent-screen-tap-health".into())
        .spawn(|| {
            loop {
                observer_token();
                thread::sleep(std::time::Duration::from_millis(tap_health::CHECK_EVERY_MS));
            }
        });
    if spawned.is_err() {
        STARTED.store(false, Ordering::SeqCst);
    }
}

pub(super) fn observer_token_with(
    state: &ObserverState,
    tap_enabled: impl FnOnce() -> bool,
) -> Option<ObserverToken> {
    let before = state.token()?;
    if !tap_enabled() {
        // WindowServer turned the tap off: end the span now rather than
        // when the tap's thread hears of it, as its own disable would.
        if state.disable_span(before) {
            observer_ended_by_check();
        }
        return None;
    }
    let after = state.token()?;
    (after == before).then_some(after)
}

/// Seconds since the user's last noted event. None while the observer
/// isn't watching, and until it has seen an event since it began. No
/// WindowServer call: `user_idle` bounds its fallback with it.
pub(crate) fn observer_user_idle() -> Option<f64> {
    OBSERVER.idle_at(now_us())
}

/// Idle seconds for all tapped input types while the observer is watching and
/// a live check from the last `MAX_AGE_US` vouches for its tap, unaffected
/// by Agent Screen posts, and the check's age in seconds; None when the
/// observer is not watching, disabled, or unchecked. Makes no WindowServer
/// call, so the main thread may ask. The check vouches only for input up to
/// its start: `tap_health::idle_since_check` judges what came after.
pub fn observer_tapped_idle(raw_hid_secs: f64) -> Option<(f64, f64)> {
    let now = now_us();
    let check = vouched_check(&OBSERVER, &HEALTH, now)?;
    let tapped = OBSERVER.tapped_idle_at(raw_hid_secs, now)?;
    let age = std::time::Duration::from_micros(now.saturating_sub(check.at_us));
    Some((tapped, age.as_secs_f64()))
}

pub(super) fn observed_idle(watching: bool, last_us: u64, now_us: u64) -> Option<f64> {
    (watching && last_us > 0).then(|| now_us.saturating_sub(last_us) as f64 / 1e6)
}

pub fn watching() -> bool {
    OBSERVER.watching()
}

pub fn debug_down(on: bool) {
    OBSERVER.set_debug_down(on, now_us());
}

pub fn debug_is_down() -> bool {
    OBSERVER.debug_is_down()
}

struct SendablePort(CFRetained<CFMachPort>);

// SAFETY: `CFMachPort` is thread-safe for `CGEventTapEnable` and
// `CGEventTapIsEnabled`. The port is retained here for the life of the app.
unsafe impl Send for SendablePort {}

static TAP: std::sync::Mutex<Option<SendablePort>> = std::sync::Mutex::new(None);

static RECOVERING: AtomicBool = AtomicBool::new(false);

fn notify_user_took_input() {
    dispatch2::DispatchQueue::main().exec_async(|| native::send(Native::UserTookInput));
}

fn observer_disabled() {
    OBSERVER.disable();
    end_armed_grant();
}

/// A live check ended the observer's span: as a tap disable does, it ends
/// an armed grant.
fn observer_ended_by_check() {
    log::warn!("input queue: the observer's tap was off in WindowServer");
    end_armed_grant();
}

fn end_armed_grant() {
    if ARMED.load(Ordering::SeqCst) && !TOUCHED.swap(true, Ordering::SeqCst) {
        notify_user_took_input();
    }
}

/// Actual tap health. Makes a WindowServer call.
pub fn observer_enabled() -> bool {
    tap_port().is_some_and(|tap| CGEvent::tap_is_enabled(&tap))
}

/// The tap's port, retained, so no WindowServer call holds `TAP`'s lock.
fn tap_port() -> Option<CFRetained<CFMachPort>> {
    TAP.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|p| p.0.clone())
}

/// Whether the tap was made, read without `TAP`'s lock: the main thread asks.
static HAS_TAP: AtomicBool = AtomicBool::new(false);

/// Recover only after the shell has revoked the old grant and finished
/// releasing its inputs. Runs off the main thread so WindowServer event-tap
/// IPC never stalls the UI thread. This restores observation, never permission.
pub fn recover_observer() {
    if watching() || debug_is_down() {
        return;
    }
    let has_tap = HAS_TAP.load(Ordering::SeqCst);
    // Before Accessibility a key tap makes macOS ask for Input Monitoring:
    // the launch's guard holds here too (#342).
    if !has_tap && !crate::mac::ax::is_trusted() {
        return;
    }
    if RECOVERING.swap(true, Ordering::AcqRel) {
        return;
    }
    // The first try made no tap, as before Accessibility was granted: make
    // it now (#342). `watch` waits until it's registered or refused.
    if !has_tap {
        // At most every 5 s: each try spawns the tap's thread.
        static TRIED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
        if tried.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(5)) {
            RECOVERING.store(false, Ordering::Release);
            return;
        }
        *tried = Some(std::time::Instant::now());
        drop(tried);
        let spawned = thread::Builder::new()
            .name("agent-screen-tap-install".into())
            .spawn(|| {
                watch();
                if watching() {
                    log::info!("input queue: input observer installed late");
                }
                RECOVERING.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            RECOVERING.store(false, Ordering::Release);
        }
        return;
    }
    let _ = thread::Builder::new()
        .name("agent-screen-tap-recover".into())
        .spawn(|| {
            let published = match tap_port() {
                Some(tap) => {
                    let preparing = OBSERVER.begin_enable();
                    CGEvent::tap_enable(&tap, true);
                    let enabled = CGEvent::tap_is_enabled(&tap);
                    OBSERVER.publish_enabled(preparing, enabled, now_us())
                }
                None => false,
            };
            if published {
                observer_token();
                log::info!("input queue: input observer recovered; a new approval is required");
            }
            RECOVERING.store(false, Ordering::Release);
        });
}

/// E2E-only control hook: disable the real tap and take its timeout path.
/// The control handler gates this behind debug_methods and the e2e instance.
pub fn debug_observer_timeout() {
    if let Some(tap) = tap_port() {
        CGEvent::tap_enable(&tap, false);
    }
    observer_disabled();
}

/// Test helper for noting one user event without a live `CGEvent`.
#[cfg(test)]
pub fn user_event(kind: CGEventType) {
    user_event_at(kind, default_button_number(kind), 0);
}

/// Note one event of the user's: that it came, the buttons they hold (tracked
/// per physical `button_number` and ordered by HID `timestamp`, `0` applying
/// unconditionally), and that they took input while a grant is armed.
pub fn user_event_at(kind: CGEventType, button_number: i64, timestamp: u64) {
    note_user_input();
    user_buttons_at(kind, button_number, timestamp);
    note_user_touch(kind);
}

/// Note that the user touched input while a grant is armed, ending the grant.
/// Called outside `armed_hold`'s state lock after `held_user_buttons` already
/// ran inside it.
pub fn note_user_touch(kind: CGEventType) {
    if ARMED.load(Ordering::SeqCst) && !TOUCHED.swap(true, Ordering::SeqCst) {
        // Which input it was: a grant that ends "at the user's touch" says
        // what touched it.
        log::info!("input queue: the user's input ({}) ends the grant", kind.0);
        notify_user_took_input();
    }
}

/// Observe HID events before AppKit manufactures pointer moves when a
/// window opens under the cursor. ListenOnly neither suppresses nor
/// changes an event. Runs on its own run loop thread so user mouse moves
/// never wake the main UI thread and main-thread stalls never time out the
/// tap. Waits until registration finishes so taps installed later still
/// run ahead of this one. Failure to create the tap leaves execution disabled.
/// The one installer of the input observer, at launch and when a later try
/// recovers it: only once Accessibility is on, so macOS doesn't ask for
/// Input Monitoring, and one install at a time, so two observers never run.
/// Waits until the tap is registered or refused.
/// Process one non-disable event seen by the HID observer tap. Ignores all
/// Agent Screen tags (synthetic posts and key/armed-hold replays) so delayed
/// replays never count as fresh user input.
fn observe_tap_event_at(kind: CGEventType, mark: i64, button_number: i64, timestamp: u64) {
    if !is_agent_screen_tag(mark) {
        user_event_at(kind, button_number, timestamp);
    }
}

#[cfg(test)]
pub(super) fn observe_tap_event(kind: CGEventType, mark: i64) {
    observe_tap_event_at(kind, mark, default_button_number(kind), 0);
}

pub fn watch() {
    if !crate::mac::ax::is_trusted() {
        return;
    }
    static INSTALL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    if TAP.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return;
    }
    unsafe extern "C-unwind" fn seen(
        _proxy: CGEventTapProxy,
        kind: CGEventType,
        event: NonNull<CGEvent>,
        _context: *mut std::ffi::c_void,
    ) -> *mut CGEvent {
        let disabled = matches!(
            kind,
            CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
        );
        if disabled {
            observer_disabled();
            return event.as_ptr();
        }
        let cg = unsafe { event.as_ref() };
        let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
        let button_number =
            CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber);
        let timestamp = CGEvent::timestamp(Some(cg));
        observe_tap_event_at(kind, mark, button_number, timestamp);
        // A listen-only callback never replaces the original event.
        event.as_ptr()
    }
    let kinds = [
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];
    let mask = kinds.iter().fold(0, |mask, kind| mask | (1_u64 << kind.0));
    // The clock starts here, so the tap's callback only reads it.
    now_us();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let spawned = thread::Builder::new()
        .name("agent-screen-input-watch".into())
        .spawn(move || {
            let Some(tap) = (unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::ListenOnly,
                    mask,
                    Some(seen),
                    std::ptr::null_mut(),
                )
            }) else {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    log::warn!("input queue: input observer unavailable; real input is disabled");
                }
                let _ = ready_tx.send(());
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                let _ = ready_tx.send(());
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                let _ = ready_tx.send(());
                return;
            };
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            let preparing = OBSERVER.begin_enable();
            CGEvent::tap_enable(&tap, true);
            let enabled = CGEvent::tap_is_enabled(&tap);
            *TAP.lock().unwrap_or_else(|e| e.into_inner()) = Some(SendablePort(tap));
            HAS_TAP.store(true, Ordering::SeqCst);
            OBSERVER.publish_enabled(preparing, enabled, now_us());
            check_health_forever();
            let _ = ready_tx.send(());
            CFRunLoop::run();
            drop(source);
        });
    if spawned.is_ok() {
        let _ = ready_rx.recv();
    }
}
