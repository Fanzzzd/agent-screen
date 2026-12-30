#[cfg(test)]
use super::buttons::default_button_number;
use super::buttons::user_buttons_at;
use super::is_agent_screen_tag;
use crate::mac::clock::{Capture, Stamp};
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

/// A monotonic token representing one uninterrupted span of observer
/// watching. Any tap disable, recovery, or debug-down transition produces a
/// new token so callers comparing two tokens never miss an outage in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObserverToken(u64, u64);

#[cfg(test)]
impl ObserverToken {
    pub(crate) const fn for_test(epoch: u64) -> Self {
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
    /// The latest user event ever observed, kept across outages: `last_us`
    /// starts again at each enable, this never does. Caps the `POSTED`
    /// fallback while the observer is down, so a user event it saw right
    /// after an Agent Screen post isn't read as the post (#505).
    seen_us: AtomicU64,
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
            seen_us: AtomicU64::new(0),
            watching_since_us: AtomicU64::new(0),
        }
    }

    pub(super) fn record_input(&self, at_us: u64) {
        self.last_us.fetch_max(at_us, Ordering::SeqCst);
        self.seen_us.fetch_max(at_us, Ordering::SeqCst);
    }

    /// Seconds since the latest user event the observer ever saw, watching
    /// or not. None before the first.
    pub(super) fn seen_idle_at(&self, now_us: u64) -> Option<f64> {
        let seen = self.seen_us.load(Ordering::SeqCst);
        (seen > 0)
            .then(|| std::time::Duration::from_micros(now_us.saturating_sub(seen)).as_secs_f64())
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
        // The update always succeeds, so `Ok` and `Err` both hold the previous state.
        let (Ok(prev) | Err(prev)) =
            self.state
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    Some((s & !1).wrapping_add(2))
                });
        let preparing = (prev & !1).wrapping_add(2);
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

    /// Mark the observer disabled and advance its epoch.
    pub(super) fn disable(&self) {
        // The update always succeeds.
        self.state
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                Some((s & !1).wrapping_add(2))
            })
            .ok();
    }

    /// Toggle `debugAutonomy observerDown`, advancing `debug`'s epoch on
    /// every real transition and clearing `last_us` before re-enabling.
    pub(super) fn set_debug_down(&self, on: bool, at_us: u64) {
        if on {
            // Already down is the expected `Err`.
            self.debug
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    (s & 1 == 0).then_some(s.wrapping_add(1))
                })
                .ok();
        } else if self.debug_is_down() {
            self.last_us.store(0, Ordering::SeqCst);
            self.watching_since_us.store(at_us, Ordering::SeqCst);
            // Already up is the expected `Err`.
            self.debug
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    (s & 1 != 0).then_some(s.wrapping_add(1))
                })
                .ok();
        }
    }

    #[cfg(test)]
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
            return Some(micros_to_secs(now_us.saturating_sub(last)));
        }
        let since = self.watching_since_us.load(Ordering::SeqCst);
        let watched_secs = if since > 0 {
            micros_to_secs(now_us.saturating_sub(since))
        } else {
            0.0
        };
        Some(raw_hid_secs.max(watched_secs))
    }
}

/// A missing or disabled observer prevents real input and Keyboard Borrow.
static OBSERVER: ObserverState = ObserverState::new();

pub(crate) fn atomic_token() -> Option<ObserverToken> {
    OBSERVER.token()
}

impl ObserverToken {
    pub(crate) fn epoch(self) -> (u64, u64) {
        (self.0, self.1)
    }
}

/// How many of the user's events were noted. Strictly monotonic; never resets.
static USER_INPUT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Every event of the user's, those `USER_INPUT_SEQ` leaves out included.
static USER_ACTIVITY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Microseconds on a monotonic clock that starts at the first call, never 0.
pub(super) fn now_us() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(
        EPOCH
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_micros(),
    )
    .unwrap_or(u64::MAX)
    .max(1)
}

/// Update idle timestamp without advancing `USER_INPUT_SEQ`, used while
/// `armed_hold` is locked so Auto's idle clock sees attempted user input
/// without aborting an active Keyboard Borrow or pointer return. It ends
/// `UserStill::holds`.
pub(crate) fn note_user_activity() {
    OBSERVER.record_input(now_us());
    USER_ACTIVITY_SEQ.fetch_add(1, Ordering::SeqCst);
    #[cfg(test)]
    ACTIVITY_HERE.with(|n| n.set(n.get() + 1));
}

/// Record a user input event and advance `USER_INPUT_SEQ`.
pub(crate) fn note_user_input() {
    note_user_activity();
    USER_INPUT_SEQ.fetch_add(1, Ordering::SeqCst);
    #[cfg(test)]
    NOTED_HERE.with(|n| n.set(n.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// Notes made on this thread: tests run side by side and share the count.
    static NOTED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ACTIVITY_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many events the calling test's thread noted.
#[cfg(test)]
pub(crate) fn noted_here() -> u64 {
    NOTED_HERE.with(std::cell::Cell::get)
}

/// How many events the calling test's thread noted, locked input included.
#[cfg(test)]
pub(crate) fn activity_here() -> u64 {
    ACTIVITY_HERE.with(std::cell::Cell::get)
}

/// How many of the user's events were noted so far. A Keyboard Borrow
/// compares two readings: any difference is the user's touch, whatever
/// Agent Screen posted meanwhile.
pub(crate) fn user_input_seq() -> u64 {
    USER_INPUT_SEQ.load(Ordering::SeqCst)
}

/// How many of the user's events came so far, counting those an input lock
/// kept from their apps.
pub(super) fn user_activity_seq() -> u64 {
    USER_ACTIVITY_SEQ.load(Ordering::SeqCst)
}

/// The observer's current continuous-watching token, or None when it is not
/// watching or its `CGEventTap` is currently disabled in WindowServer (even if
/// a stalled tap thread has not yet processed `TapDisabledByTimeout`).
/// Two equal tokens prove no disable or recovery occurred between the two reads.
/// Makes a WindowServer call. Each answer is kept for `tidy_tapped_idle`.
pub(crate) fn observer_token() -> Option<ObserverToken> {
    let seq = CHECK_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let at_us = now_us();
    let token = observer_token_with(&OBSERVER, || {
        tap_port().is_some_and(|tap| CGEvent::tap_is_enabled(&tap))
    });
    HEALTH
        .lock()
        .record(seq, token.map(|token| tap_health::Check { token, at_us }));
    token
}

/// Proof that the user touched nothing since `capture`. Without a watching
/// observer it never holds, so an unseen touch cannot pass for stillness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UserStill {
    pub(super) token: Option<ObserverToken>,
    pub(super) input_seq: u64,
    pub(super) activity_seq: u64,
    pub(super) emergency_seq: u64,
}

impl UserStill {
    /// Makes a WindowServer call.
    pub(crate) fn capture() -> Self {
        Self {
            input_seq: user_input_seq(),
            activity_seq: user_activity_seq(),
            emergency_seq: crate::mac::armed_hold::emergency_seq(),
            token: observer_token(),
        }
    }

    /// Whether no input, observer outage or emergency unlock came since
    /// `capture`. Input an input lock swallowed counts. Makes a WindowServer call.
    pub(crate) fn holds(&self) -> bool {
        self.holds_with(
            observer_token,
            user_input_seq,
            user_activity_seq,
            crate::mac::armed_hold::emergency_seq,
        )
    }

    /// Whether no emergency unlock came since `capture`, nor, unless
    /// `touch_allowed`, input or an observer outage. Input an input lock
    /// swallowed is no touch. Makes a WindowServer call.
    pub(super) fn left_alone(&self, touch_allowed: bool) -> bool {
        self.left_alone_with(
            touch_allowed,
            observer_token,
            user_input_seq,
            crate::mac::armed_hold::emergency_seq,
        )
    }

    pub(super) fn left_alone_with(
        &self,
        touch_allowed: bool,
        token: impl FnOnce() -> Option<ObserverToken>,
        input_seq: impl FnOnce() -> u64,
        emergency_seq: impl FnOnce() -> u64,
    ) -> bool {
        (touch_allowed || self.untouched_with(token, input_seq))
            && self.emergency_seq == emergency_seq()
    }

    pub(super) fn holds_with(
        &self,
        token: impl FnOnce() -> Option<ObserverToken>,
        input_seq: impl FnOnce() -> u64,
        activity_seq: impl FnOnce() -> u64,
        emergency_seq: impl FnOnce() -> u64,
    ) -> bool {
        self.untouched_with(token, input_seq)
            && self.activity_seq == activity_seq()
            && self.emergency_seq == emergency_seq()
    }

    fn untouched_with(
        &self,
        token: impl FnOnce() -> Option<ObserverToken>,
        input_seq: impl FnOnce() -> u64,
    ) -> bool {
        self.token.is_some() && self.token == token() && self.input_seq == input_seq()
    }
}

/// The tap's port, retained, so the WindowServer call doesn't hold `TAP`'s
/// lock, which `recover_observer` takes on the main thread.
fn tap_port() -> Option<CFRetained<CFMachPort>> {
    TAP.lock().as_ref().map(|p| p.0.clone())
}

/// The latest live check of the tap, made off the main thread.
static HEALTH: parking_lot::Mutex<tap_health::Health<ObserverToken>> =
    parking_lot::Mutex::new(tap_health::Health::new());

/// Numbers the live checks as they begin.
static CHECK_SEQ: AtomicU64 = AtomicU64::new(0);

/// The latest live check, when it vouches for the observer's current token.
pub(super) fn vouched_check(
    state: &ObserverState,
    health: &parking_lot::Mutex<tap_health::Health<ObserverToken>>,
    now_us: u64,
) -> Option<tap_health::Check<ObserverToken>> {
    let current = state.token()?;
    let check = health.lock().check().copied();
    tap_health::vouches(check.as_ref(), &current, now_us)
        .then_some(check)
        .flatten()
}

/// Ask WindowServer about the tap once, off the main thread, so the next
/// `tidy_tapped_idle` has a fresh check. The spares' tidy calls it just
/// before each tidy, and once more after its window probe (#505).
pub(crate) fn check_tap_health() {
    observer_token();
}

/// How many live checks of the tap began, for `debugInputObserver`.
pub(crate) fn tap_checks() -> u64 {
    CHECK_SEQ.load(Ordering::SeqCst)
}

/// Seconds since the latest user event the observer saw, across outages.
/// Caps the idle fallbacks while it isn't watching.
pub(crate) fn last_seen_idle() -> Option<f64> {
    OBSERVER.seen_idle_at(now_us())
}

pub(super) fn observer_token_with(
    state: &ObserverState,
    tap_enabled: impl FnOnce() -> bool,
) -> Option<ObserverToken> {
    let before = state.token()?;
    if !tap_enabled() {
        return None;
    }
    let after = state.token()?;
    (after == before).then_some(after)
}

/// Seconds since the user's last noted event. None while the observer
/// isn't watching, and until it has seen an event since it began.
#[cfg(test)]
pub(crate) fn observer_user_idle() -> Option<f64> {
    OBSERVER.idle_at(now_us())
}

/// Idle seconds for all tapped input types while the observer is watching and
/// its tap is live in WindowServer, unaffected by Agent Screen posts; None
/// when the observer is not watching or disabled.
pub(crate) fn observer_tapped_idle(raw_hid_secs: f64) -> Option<f64> {
    observer_token()?;
    OBSERVER.tapped_idle_at(raw_hid_secs, now_us())
}

/// As `observer_tapped_idle`, with no WindowServer call: the latest check
/// off the main thread vouches for the tap instead, and its age in seconds
/// comes along (`tap_health::idle_since_check`). Only for paths that tidy up
/// after the user; none that decides on the user's input.
pub(crate) fn tidy_tapped_idle(raw_hid_secs: f64) -> Option<(f64, f64)> {
    let now = now_us();
    let check = vouched_check(&OBSERVER, &HEALTH, now)?;
    let tapped = OBSERVER.tapped_idle_at(raw_hid_secs, now)?;
    let age = std::time::Duration::from_micros(now.saturating_sub(check.at_us));
    Some((tapped, age.as_secs_f64()))
}

/// Lock-free variant of `observer_tapped_idle` (no `CGEventTapIsEnabled` IPC)
/// used by `ime::note_posted` right before `CGEvent::post` so key posting
/// never inserts a live tap IPC after `send_keys`'s final touch check.
pub(crate) fn cached_observer_tapped_idle(raw_hid_secs: f64) -> Option<f64> {
    OBSERVER.tapped_idle_at(raw_hid_secs, now_us())
}

#[cfg(test)]
pub(super) fn observed_idle(watching: bool, last_us: u64, now_us: u64) -> Option<f64> {
    (watching && last_us > 0).then(|| micros_to_secs(now_us.saturating_sub(last_us)))
}

pub(crate) fn watching() -> bool {
    OBSERVER.watching()
}

pub(crate) fn debug_down(on: bool) {
    OBSERVER.set_debug_down(on, now_us());
    if on {
        crate::mac::activation_hold::on_observer_disabled();
    }
}

pub(crate) fn debug_is_down() -> bool {
    OBSERVER.debug_is_down()
}

struct SendablePort(CFRetained<CFMachPort>);

// SAFETY: `CFMachPort` is thread-safe for `CGEventTapEnable` and `CGEventTapIsEnabled`. The port is retained here for the life of the app.
unsafe impl Send for SendablePort {}

static TAP: parking_lot::Mutex<Option<SendablePort>> = parking_lot::Mutex::new(None);

static RECOVERING: AtomicBool = AtomicBool::new(false);

fn notify_user_took_input() {
    dispatch2::DispatchQueue::main().exec_async(|| native::send(Native::UserTookInput));
}

fn observer_disabled() {
    OBSERVER.disable();
    crate::mac::activation_hold::on_observer_disabled();
    if super::turn::touch() {
        notify_user_took_input();
    }
}

/// Actual tap health.
pub(crate) fn observer_enabled() -> bool {
    tap_port().is_some_and(|tap| CGEvent::tap_is_enabled(&tap))
}

/// Recover only after the shell has revoked the old grant and finished
/// releasing its inputs. Runs off the main thread so WindowServer event-tap
/// IPC never stalls the UI thread. This restores observation, never permission.
/// No thread holds `TAP` across a WindowServer call, and a recovery under
/// way returns here before taking it (#505).
pub(crate) fn recover_observer() {
    if watching() || debug_is_down() || RECOVERING.load(Ordering::Acquire) {
        return;
    }
    let has_tap = TAP.lock().is_some();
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
        static TRIED: parking_lot::Mutex<Option<std::time::Instant>> =
            parking_lot::Mutex::new(None);
        let mut tried = TRIED.lock();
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
                    tracing::info!("input queue: input observer installed late");
                }
                RECOVERING.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            RECOVERING.store(false, Ordering::Release);
        }
        return;
    }
    let spawned = thread::Builder::new()
        .name("agent-screen-tap-recover".into())
        .spawn(|| {
            // The port, retained, so the WindowServer calls below don't
            // hold `TAP`, which `recover_observer` reads on the main thread.
            let published = tap_port().is_some_and(|tap| {
                let preparing = OBSERVER.begin_enable();
                CGEvent::tap_enable(&tap, true);
                let enabled = CGEvent::tap_is_enabled(&tap);
                OBSERVER.publish_enabled(preparing, enabled, now_us())
            });
            if published {
                tracing::info!("input queue: input observer recovered; a new approval is required");
            }
            RECOVERING.store(false, Ordering::Release);
        });
    // A guard left set would stop every later recovery.
    if let Err(why) = spawned {
        tracing::warn!("input queue: could not start the observer's recovery: {why}");
        RECOVERING.store(false, Ordering::Release);
    }
}

/// E2E-only control hook: disable the real tap and take its timeout path.
/// The control handler gates this behind `debug_methods` and the e2e instance.
pub(crate) fn debug_observer_timeout() {
    if let Some(tap) = tap_port() {
        CGEvent::tap_enable(&tap, false);
    }
    observer_disabled();
}

/// Test helper for noting one user event without a live `CGEvent`.
#[cfg(test)]
pub(crate) fn user_event(kind: CGEventType) {
    user_event_at(kind, default_button_number(kind), None);
}

/// Note one event of the user's: that it came, the buttons they hold (tracked
/// per physical `button_number` and ordered by HID `timestamp`, `None` applying
/// unconditionally), and that they took input while a grant is armed.
pub(crate) fn user_event_at(kind: CGEventType, button_number: i64, timestamp: Option<Stamp>) {
    if crate::mac::armed_hold::locked() {
        note_user_activity();
        user_buttons_at(kind, button_number, timestamp);
        return;
    }
    note_user_input();
    user_buttons_at(kind, button_number, timestamp);
    note_user_touch(kind);
}

/// Note that the user touched input while a grant is armed, ending the grant.
pub(crate) fn note_user_touch(kind: CGEventType) {
    if crate::mac::armed_hold::locked() {
        return;
    }
    if super::turn::touch() {
        // Which input it was: a grant that ends "at the user's touch" says
        // what touched it.
        tracing::info!("input queue: the user's input ({}) ends the grant", kind.0);
        notify_user_took_input();
    }
}

/// Process one non-disable event seen by the HID observer tap. Ignores all
/// Agent Screen tags (synthetic posts and key/armed-hold replays) so delayed
/// replays never count as fresh user input.
fn observe_tap_event_at(
    kind: CGEventType,
    mark: i64,
    button_number: i64,
    timestamp: Option<Stamp>,
) {
    if !is_agent_screen_tag(mark) {
        user_event_at(kind, button_number, timestamp);
    }
}

#[cfg(test)]
pub(super) fn observe_tap_event(kind: CGEventType, mark: i64) {
    observe_tap_event_at(kind, mark, default_button_number(kind), None);
}

static INSTALL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

static UNAVAILABLE_SAID: AtomicBool = AtomicBool::new(false);

fn micros_to_secs(us: u64) -> f64 {
    std::time::Duration::from_micros(us).as_secs_f64()
}

/// The observer's callback, on the tap's thread.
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
    // SAFETY: CoreGraphics hands the callback a non-null pointer to an event that stays alive and unaliased for the duration of the callback.
    let cg = unsafe { event.as_ref() };
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    let button_number =
        CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber);
    if kind == CGEventType::KeyDown && !is_agent_screen_tag(mark) {
        crate::mac::activation_hold::on_cancel_shortcut_hid(cg);
    }
    let timestamp = Capture::read(cg).decoded.ok();
    observe_tap_event_at(kind, mark, button_number, timestamp);
    // A listen-only callback never replaces the original event.
    event.as_ptr()
}

/// Observe HID events before AppKit manufactures pointer moves when a
/// window opens under the cursor. `ListenOnly` neither suppresses nor
/// changes an event. Runs on its own run loop thread so user mouse moves
/// never wake the main UI thread and main-thread stalls never time out the
/// tap. Waits until registration finishes so taps installed later still
/// run ahead of this one. Failure to create the tap leaves execution disabled.
/// The one installer of the input observer, at launch and when a later try
/// recovers it: only once Accessibility is on, so macOS doesn't ask for
/// Input Monitoring, and one install at a time, so two observers never run.
/// Waits until the tap is registered or refused.
pub(crate) fn watch() {
    if !crate::mac::ax::is_trusted() {
        return;
    }
    crate::mac::activation_hold::preinstall();
    let _one = INSTALL.lock();
    if TAP.lock().is_some() {
        return;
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
            // SAFETY: `seen` has the callback signature `CGEventTapCallBack` wants and only reads the event it is
            // handed. The user-info pointer is null because `seen` ignores it.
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
                if !UNAVAILABLE_SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        "input queue: input observer unavailable; real input is disabled"
                    );
                }
                // The installer may have stopped waiting; a failed send then needs no
                // answer.
                ready_tx.send(()).ok();
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                ready_tx.send(()).ok();
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                ready_tx.send(()).ok();
                return;
            };
            // SAFETY: `kCFRunLoopCommonModes` is a process-lifetime CoreFoundation constant, only read here.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            let preparing = OBSERVER.begin_enable();
            CGEvent::tap_enable(&tap, true);
            let enabled = CGEvent::tap_is_enabled(&tap);
            *TAP.lock() = Some(SendablePort(tap));
            OBSERVER.publish_enabled(preparing, enabled, now_us());
            ready_tx.send(()).ok();
            CFRunLoop::run();
            drop(source);
        });
    if spawned.is_ok() {
        ready_rx.recv().ok();
    }
}
