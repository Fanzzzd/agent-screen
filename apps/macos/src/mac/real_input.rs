//! The Input Queue's executor (ADR 0013): one complete drag, click or
//! menu item with the user's own pointer, during an Input Grant the user
//! allowed. Events go to the HID system, so the pointer really moves and
//! the session's button really reads down, as Chromium needs. Each event
//! carries `TAG`, which tells it from the user's own input: while armed,
//! any untagged mouse or key event is the user taking control back.

use super::native::{self, Native};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::key_hold::UserButtons;
use agent_screen_model::menu_press;
use agent_screen_model::real_click::{self, Event};
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CGPoint, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType, CGMouseButton,
    CGScrollEventUnit,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// Keyboard Borrow and a real-input loan use the same session input and
/// cannot overlap, even if their target processes differ.
pub static SESSION_INPUT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// "ASQ!" in the event's source user data.
pub const TAG: i64 = 0x4153_5121;
/// Half the points per move of the pointer's glide to a menu: small enough
/// for menu tracking to follow it.
const STEP: f64 = 4.0;

static ARMED: AtomicBool = AtomicBool::new(false);
static TOUCHED: AtomicBool = AtomicBool::new(false);
/// Lock-free per-button tracker packing `(last_ts << 2) | (held << 1) | delivered`
/// into one `AtomicU64` per physical mouse button (0 = Left, 1 = Right,
/// 2 = Middle, 3..31 = auxiliary buttons). Separating physical button numbers
/// and comparing HID event timestamps prevents an auxiliary button release from
/// clearing a still-held middle press, and prevents an older passed event on
/// the passive `ListenOnly` observer thread from clobbering a newer swallowed
/// event reported from the active `private-press` tap thread.
struct UserButtonState {
    slots: [AtomicU64; 32],
}

impl UserButtonState {
    const DELIVERED: u64 = 1;
    const HELD: u64 = 2;
    const MAX_TS: u64 = (1u64 << 62) - 1;

    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; 32],
        }
    }

    const fn slot_bit(slot: usize) -> u8 {
        match slot {
            0 => LEFT,
            1 => RIGHT,
            _ => OTHER,
        }
    }

    const fn pack(ts: u64, delivered: bool, held: bool) -> u64 {
        (ts << 2) | if held { Self::HELD } else { 0 } | if delivered { Self::DELIVERED } else { 0 }
    }

    fn update_slot(&self, slot: usize, timestamp: Option<u64>, change: impl Fn(&mut UserButtons)) {
        if slot >= self.slots.len() {
            return;
        }
        let bit = Self::slot_bit(slot);
        let ts = timestamp.map(|t| t.min(Self::MAX_TS));
        let _ = self.slots[slot].fetch_update(Ordering::SeqCst, Ordering::SeqCst, |raw| {
            let prev_ts = raw >> 2;
            let new_ts = match ts {
                Some(t) if t != 0 && t < prev_ts => return None,
                Some(t) => t.max(prev_ts),
                None => prev_ts,
            };
            let mut buttons = UserButtons {
                delivered: if (raw & Self::DELIVERED) != 0 { bit } else { 0 },
                held: if (raw & Self::HELD) != 0 { bit } else { 0 },
            };
            change(&mut buttons);
            Some(Self::pack(
                new_ts,
                (buttons.delivered & bit) != 0,
                (buttons.held & bit) != 0,
            ))
        });
    }

    fn on_delivered_at(&self, slot: usize, down: bool, timestamp: u64) {
        let bit = Self::slot_bit(slot);
        self.update_slot(slot, Some(timestamp), |b| b.on_delivered(bit, down));
    }

    fn on_held(&self, slot: usize, down: bool) {
        let bit = Self::slot_bit(slot);
        self.update_slot(slot, None, |b| b.on_held(bit, down));
    }

    fn on_replayed(&self, slot: usize, down: bool) {
        let bit = Self::slot_bit(slot);
        self.update_slot(slot, None, |b| b.on_replayed(bit, down));
    }

    fn clear_held(&self) {
        for slot in &self.slots {
            slot.fetch_and(!Self::HELD, Ordering::SeqCst);
        }
    }

    fn snapshot(&self) -> UserButtons {
        let mut delivered = 0u8;
        let mut held = 0u8;
        for (idx, slot) in self.slots.iter().enumerate() {
            let raw = slot.load(Ordering::SeqCst);
            let bit = Self::slot_bit(idx);
            if (raw & Self::DELIVERED) != 0 {
                delivered |= bit;
            }
            if (raw & Self::HELD) != 0 {
                held |= bit;
            }
        }
        UserButtons { delivered, held }
    }
}

/// The user's mouse buttons as `UserButtons` packs them: a press macOS has
/// takes precedence over releasing our synthetic button, and one the armed
/// hold swallowed does not. Lock-free, as the observer tap's callback
/// updates it.
static USER_DOWN: UserButtonState = UserButtonState::new();
const LEFT: u8 = UserButtons::LEFT;
const RIGHT: u8 = UserButtons::RIGHT;
const OTHER: u8 = UserButtons::OTHER;

/// Whether `EventSourceUserData` marks an event Agent Screen itself posted
/// or replayed (`real_input::TAG`, `key_hold::TAG`, or `armed_hold::TAG`).
pub(crate) fn is_agent_screen_tag(mark: i64) -> bool {
    mark == TAG || mark == super::key_hold::TAG || mark == super::armed_hold::TAG
}

fn buttons() -> UserButtons {
    USER_DOWN.snapshot()
}

/// The user holds a mouse button, as the observer saw it or the armed hold
/// swallowed it.
pub fn user_button_down() -> bool {
    buttons().any_down()
}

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
struct ObserverState {
    state: AtomicU64,
    debug: AtomicU64,
    last_us: AtomicU64,
    /// When the current continuous-watching span became active (recorded AFTER
    /// `tap_enable` succeeds and BEFORE `publish_enabled`), so `tapped_idle`
    /// has a guaranteed lower bound even before the first user event arrives.
    watching_since_us: AtomicU64,
}

impl ObserverState {
    const fn new() -> Self {
        Self {
            state: AtomicU64::new(0),
            debug: AtomicU64::new(0),
            last_us: AtomicU64::new(0),
            watching_since_us: AtomicU64::new(0),
        }
    }

    fn record_input(&self, at_us: u64) {
        self.last_us.fetch_max(at_us, Ordering::SeqCst);
    }

    fn debug_is_down(&self) -> bool {
        self.debug.load(Ordering::SeqCst) & 1 != 0
    }

    fn watching(&self) -> bool {
        (self.state.load(Ordering::SeqCst) & 1 != 0) && !self.debug_is_down()
    }

    fn token(&self) -> Option<ObserverToken> {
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
    fn begin_enable(&self) -> u64 {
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
    fn publish_enabled(&self, preparing: u64, enabled: bool, enabled_at_us: u64) -> bool {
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
    fn disable(&self) {
        let _ = self
            .state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                Some((s & !1).wrapping_add(2))
            });
    }

    /// Toggle `debugAutonomy observerDown`, advancing `debug`'s epoch on
    /// every real transition and clearing `last_us` before re-enabling.
    fn set_debug_down(&self, on: bool, at_us: u64) {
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

    #[cfg(test)]
    fn idle_at(&self, now_us: u64) -> Option<f64> {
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
    fn tapped_idle_at(&self, raw_hid_secs: f64, now_us: u64) -> Option<f64> {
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
fn now_us() -> u64 {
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
pub fn observer_token() -> Option<ObserverToken> {
    observer_token_with(&OBSERVER, || {
        TAP.lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0))
    })
}

fn observer_token_with(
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
pub fn observer_user_idle() -> Option<f64> {
    OBSERVER.idle_at(now_us())
}

/// Idle seconds for all tapped input types while the observer is watching and
/// its tap is live in WindowServer, unaffected by Agent Screen posts; None
/// when the observer is not watching or disabled.
pub fn observer_tapped_idle(raw_hid_secs: f64) -> Option<f64> {
    observer_token()?;
    OBSERVER.tapped_idle_at(raw_hid_secs, now_us())
}

/// Lock-free variant of `observer_tapped_idle` (no `CGEventTapIsEnabled` IPC)
/// used by `ime::note_posted` right before `CGEvent::post` so key posting
/// never inserts a live tap IPC after `send_keys`'s final touch check.
pub fn cached_observer_tapped_idle(raw_hid_secs: f64) -> Option<f64> {
    OBSERVER.tapped_idle_at(raw_hid_secs, now_us())
}

#[cfg(test)]
fn observed_idle(watching: bool, last_us: u64, now_us: u64) -> Option<f64> {
    (watching && last_us > 0).then(|| now_us.saturating_sub(last_us) as f64 / 1e6)
}

/// The app a loan is pressing in, 0 for none. The guard that gives the
/// front back to the user's app and the reminder leave it alone.
static HOLDING: AtomicI32 = AtomicI32::new(0);
/// Whether a YOLO loan currently holds the mouse detached from the cursor.
static DETACHED: AtomicBool = AtomicBool::new(false);
/// Serializes pointer-ownership transitions (arming a grant, holding a loan,
/// detaching the mouse for YOLO) against cursor-guard pull-backs so the guard
/// can never warp an active loan's cursor or reattach a YOLO loan's mouse.
static POINTER_OWNERSHIP: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWarpMouseCursorPosition(point: CGPoint) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGEventSourceButtonState(state: CGEventSourceStateID, button: u32) -> bool;
    fn CGEventSourceFlagsState(state: CGEventSourceStateID) -> CGEventFlags;
}

/// Watch for the user's own input from now on, or stop. Either clears a
/// touch from an earlier grant.
pub fn arm(on: bool) {
    let _guard = POINTER_OWNERSHIP.lock().unwrap_or_else(|e| e.into_inner());
    TOUCHED.store(false, Ordering::SeqCst);
    ARMED.store(on, Ordering::SeqCst);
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

pub fn armed() -> bool {
    ARMED.load(Ordering::SeqCst)
}

/// The user touched the mouse or keyboard while armed.
pub fn touched() -> bool {
    TOUCHED.load(Ordering::SeqCst) || !watching()
}

/// Whether the executor may move or detach the pointer now: during a grant it
/// watches, while a loan presses, or while a YOLO loan holds the mouse
/// detached.
pub fn in_use() -> bool {
    armed() || HOLDING.load(Ordering::SeqCst) != 0 || DETACHED.load(Ordering::SeqCst)
}

/// Run `f` while pointer ownership cannot transition into an Input Loan
/// (armed grant, holding loan, or detached YOLO mouse). Returns `None` if an
/// Input Loan already owns the pointer.
pub fn with_cursor_guard_turn<R>(f: impl FnOnce() -> R) -> Option<R> {
    let _guard = POINTER_OWNERSHIP.lock().unwrap_or_else(|e| e.into_inner());
    if in_use() {
        return None;
    }
    Some(f())
}

/// Non-blocking counterpart to `with_cursor_guard_turn` for the HID event tap:
/// returns `None` immediately on lock contention or while an Input Loan owns
/// the pointer.
pub fn try_cursor_guard_turn<R>(f: impl FnOnce() -> R) -> Option<R> {
    let _guard = POINTER_OWNERSHIP.try_lock().ok()?;
    if in_use() {
        return None;
    }
    Some(f())
}

pub fn holding(pid: i32) -> bool {
    pid != 0 && HOLDING.load(Ordering::SeqCst) == pid
}

/// An event this module posted.
pub fn is_ours(event: &NSEvent) -> bool {
    event.CGEvent().is_some_and(|e| {
        CGEvent::integer_value_field(Some(&e), CGEventField::EventSourceUserData) == TAG
    })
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
    if ARMED.load(Ordering::SeqCst) && !TOUCHED.swap(true, Ordering::SeqCst) {
        notify_user_took_input();
    }
}

/// Actual tap health.
pub fn observer_enabled() -> bool {
    let tap = TAP.lock().unwrap_or_else(|e| e.into_inner());
    tap.as_ref().is_some_and(|p| CGEvent::tap_is_enabled(&p.0))
}

/// Recover only after the shell has revoked the old grant and finished
/// releasing its inputs. Runs off the main thread so WindowServer event-tap
/// IPC never stalls the UI thread. This restores observation, never permission.
pub fn recover_observer() {
    if watching() || debug_is_down() {
        return;
    }
    let has_tap = TAP.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    // Before Accessibility a key tap makes macOS ask for Input Monitoring:
    // the launch's guard holds here too (#342).
    if !has_tap && !super::ax::is_trusted() {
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
            let published = {
                let tap = TAP.lock().unwrap_or_else(|e| e.into_inner());
                match tap.as_ref() {
                    Some(p) => {
                        let preparing = OBSERVER.begin_enable();
                        CGEvent::tap_enable(&p.0, true);
                        let enabled = CGEvent::tap_is_enabled(&p.0);
                        OBSERVER.publish_enabled(preparing, enabled, now_us())
                    }
                    None => false,
                }
            };
            if published {
                log::info!("input queue: input observer recovered; a new approval is required");
            }
            RECOVERING.store(false, Ordering::Release);
        });
}

/// E2E-only control hook: disable the real tap and take its timeout path.
/// The control handler gates this behind debug_methods and the e2e instance.
pub fn debug_observer_timeout() {
    if let Some(p) = TAP.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        CGEvent::tap_enable(&p.0, false);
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

/// Test helper: note one delivered mouse button transition by event type alone.
#[cfg(test)]
pub fn user_buttons(kind: CGEventType) {
    user_buttons_at(kind, default_button_number(kind), 0);
}

/// Note the button transition carried by a real or held `CGEvent`, preserving
/// its physical `MouseEventButtonNumber` and HID timestamp.
pub fn user_buttons_event(event: &CGEvent) {
    if let Some((down, slot)) = event_button_slot(event) {
        let timestamp = CGEvent::timestamp(Some(event));
        USER_DOWN.on_delivered_at(slot, down, timestamp);
    }
}

#[cfg(test)]
fn default_button_number(kind: CGEventType) -> i64 {
    match kind {
        CGEventType::LeftMouseDown | CGEventType::LeftMouseUp => 0,
        CGEventType::RightMouseDown | CGEventType::RightMouseUp => 1,
        CGEventType::OtherMouseDown | CGEventType::OtherMouseUp => 2,
        _ => 0,
    }
}

fn user_buttons_at(kind: CGEventType, button_number: i64, timestamp: u64) {
    if let Some((down, slot)) = button_slot_change(kind, button_number) {
        USER_DOWN.on_delivered_at(slot, down, timestamp);
    }
}

fn event_button_slot(event: &CGEvent) -> Option<(bool, usize)> {
    let kind = CGEvent::r#type(Some(event));
    let button_number =
        CGEvent::integer_value_field(Some(event), CGEventField::MouseEventButtonNumber);
    button_slot_change(kind, button_number)
}

fn button_slot_change(kind: CGEventType, button_number: i64) -> Option<(bool, usize)> {
    Some(match kind {
        CGEventType::LeftMouseDown => (true, 0),
        CGEventType::LeftMouseUp => (false, 0),
        CGEventType::RightMouseDown => (true, 1),
        CGEventType::RightMouseUp => (false, 1),
        CGEventType::OtherMouseDown => (true, (button_number.max(2) as usize).min(31)),
        CGEventType::OtherMouseUp => (false, (button_number.max(2) as usize).min(31)),
        _ => return None,
    })
}

/// Note a button change the armed hold swallowed: macOS has not seen it, so
/// a loan still releases its own button. Lock-free so callers invoke it inside
/// `armed_hold`'s `STATE` critical section alongside `held.push`.
pub fn held_user_buttons(event: &CGEvent) {
    if let Some((down, slot)) = event_button_slot(event) {
        USER_DOWN.on_held(slot, down);
    }
}

/// The armed hold posted a held button change to macOS.
pub fn replayed_user_buttons(event: &CGEvent) {
    if let Some((down, slot)) = event_button_slot(event) {
        USER_DOWN.on_replayed(slot, down);
    }
}

/// The armed hold is over: presses it never replayed are gone.
pub fn clear_held_user_buttons() {
    USER_DOWN.clear_held();
}

/// Detach the mouse from the cursor for a YOLO loan, so the user's hand
/// can't bend a drag's path, or attach it again (ADR 0025). Whether
/// WindowServer took it.
pub fn associate_mouse(connected: bool) -> bool {
    let _guard = POINTER_OWNERSHIP.lock().unwrap_or_else(|e| e.into_inner());
    let ok = unsafe { CGAssociateMouseAndMouseCursorPosition(connected) == 0 };
    if ok {
        DETACHED.store(!connected, Ordering::SeqCst);
    } else if connected {
        DETACHED.store(false, Ordering::SeqCst);
    }
    ok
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
fn observe_tap_event(kind: CGEventType, mark: i64) {
    observe_tap_event_at(kind, mark, default_button_number(kind), 0);
}

pub fn watch() {
    if !super::ax::is_trusted() {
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
            OBSERVER.publish_enabled(preparing, enabled, now_us());
            let _ = ready_tx.send(());
            CFRunLoop::run();
            drop(source);
        });
    if spawned.is_ok() {
        let _ = ready_rx.recv();
    }
}

/// The pointer, front app and its focused window at grant start, to put
/// back when it ends normally.
#[derive(Clone, Copy, Debug)]
pub struct Saved {
    pub pointer: (f64, f64),
    pub front: Option<i32>,
    /// The front app's focused window. A loan in the same app, as the
    /// agent's Chrome window beside the user's, makes its own window main,
    /// and the user's typing would go there.
    pub window: Option<u32>,
    /// Its main window, which differs when a panel has focus: a panel
    /// can't become main, and the document window it serves must.
    pub main: Option<u32>,
}

pub fn save() -> Saved {
    let pointer = CGEvent::new(None)
        .map(|e| CGEvent::location(Some(&e)))
        .map_or((0.0, 0.0), |p| (p.x, p.y));
    let front = super::app::frontmost_pid();
    let theirs = front.filter(|&p| p != std::process::id() as i32);
    let window = theirs.and_then(super::ax::focused_window_id);
    let main = theirs.and_then(|pid| {
        let app = super::ax::application(pid);
        unsafe { app.set_messaging_timeout(0.1) };
        super::ax::window_id(&*super::ax::element_attribute(&app, "AXMainWindow")?)
    });
    Saved {
        pointer,
        front,
        window,
        main,
    }
}

/// After the front app changes back, before held keys go out to it.
const REPLAY_SETTLE: Duration = Duration::from_millis(200);

/// Put the pointer and front app back. Not after the user took control:
/// that would undo what they just did.
pub fn restore(saved: Saved) {
    restore_with(saved, touched);
}

/// Put them back after a grant the Autonomy Mode opened, touched or not:
/// the user's touch ended it, and their held input goes out once their
/// pointer, front app and window are back (ADR 0025). Whether their
/// focused window is key again: their app in front, and that window
/// focused in it. Without both, the held key downs are dropped.
pub fn restore_by_mode(saved: Saved) -> bool {
    let before = super::app::frontmost_pid();
    restore_with(saved, || false);
    let Some(front) = saved.front else {
        return true;
    };
    // Agent Screen's own window, as its Settings, was in front: the loan
    // left its app there, so Agent Screen comes back itself.
    if front == std::process::id() as i32 {
        super::ime::return_front_unless(front, || false);
    }
    // macOS names the app front before its window is key again; a text
    // field that becomes key then puts its caret back, and the first held
    // keys would land out of order.
    if before != Some(front) {
        std::thread::sleep(REPLAY_SETTLE);
    }
    agent_screen_model::autonomy::replay_confirmed(
        front,
        saved.window,
        super::app::frontmost_pid(),
        saved.window.and(super::ax::focused_window_id(front)),
    )
}

/// Whether `saved`'s front app and focused window are still in front, so
/// what an armed hold kept may go out with nothing put back: the grant
/// ended before any loan moved them (#342).
pub fn still_front(saved: Saved) -> bool {
    let Some(front) = saved.front else {
        return false;
    };
    agent_screen_model::autonomy::replay_confirmed(
        front,
        saved.window,
        super::app::frontmost_pid(),
        saved.window.and(super::ax::focused_window_id(front)),
    )
}

/// The current global cursor position in top-left display points.
pub fn cursor_location() -> Option<(f64, f64)> {
    CGEvent::new(None).map(|e| {
        let p = CGEvent::location(Some(&e));
        (p.x, p.y)
    })
}

fn restore_with(saved: Saved, touched: fn() -> bool) {
    let now = CGEvent::new(None).map(|e| CGEvent::location(Some(&e)));
    log::info!(
        "input queue: restoring the pointer and front app; pointer at {:?}",
        now.map(|p| (p.x, p.y))
    );
    if touched() {
        return;
    }
    unsafe {
        CGWarpMouseCursorPosition(CGPoint::new(saved.pointer.0, saved.pointer.1));
        CGAssociateMouseAndMouseCursorPosition(true);
    }
    if !touched()
        && let Some(front) = saved.front.filter(|&p| p != std::process::id() as i32)
    {
        // Their windows first, so the app comes forward with them main
        // and focused, and their keys go back there. The main window, then
        // a focused panel apart from it, which can't become main but can
        // take focus.
        let target = |window_id| WindowTarget {
            pid: front,
            window_id,
        };
        if let Some(main) = saved.main
            && !super::ax::make_main(target(main))
        {
            log::info!("input queue: window {main} could not be made main again");
        }
        if let Some(focused) = saved.window.filter(|&w| Some(w) != saved.main) {
            let focused_again = super::ax::window_element(target(focused)).is_some_and(|w| {
                super::ax::set_attribute(
                    &w,
                    "AXFocused",
                    objc2_core_foundation::CFBoolean::new(true),
                ) || super::ax::set_attribute(
                    &w,
                    "AXMain",
                    objc2_core_foundation::CFBoolean::new(true),
                )
            });
            if !focused_again {
                log::info!("input queue: window {focused} could not be focused again");
            }
        }
        // Some apps take AXFrontmost and stay behind, as Dia did behind
        // the loan's app; the user's touch stops the wait.
        super::ime::return_front_unless(front, touched);
    }
}

/// While AeroSpace runs: how long after a loan's AX writes it keeps
/// touching the claim file, and how long the window must then keep its
/// frame before anything is pressed.
const TOUCHING: Duration = Duration::from_millis(500);
const SETTLED: Duration = Duration::from_millis(300);
/// How long a loan waits for all that before it gives up.
const SETTLE_LIMIT: Duration = Duration::from_millis(1500);

/// Whether `target`'s app is in front with `target` (or the host window of a
/// modal sheet `target`) its main window.
fn already_forward(target: WindowTarget) -> bool {
    if super::app::frontmost_pid() != Some(target.pid) {
        return false;
    }
    let app = super::ax::application(target.pid);
    unsafe { app.set_messaging_timeout(0.1) };
    let Some(main_id) =
        super::ax::element_attribute(&app, "AXMainWindow").and_then(|w| super::ax::window_id(&w))
    else {
        return false;
    };
    main_id == target.window_id
        || super::ax::host_window_element(target)
            .and_then(|w| super::ax::window_id(&w))
            .is_some_and(|host_id| host_id == main_id)
}

fn write_main(target: WindowTarget) {
    let key = objc2_core_foundation::CFString::from_static_str("AXMain");
    let yes = objc2_core_foundation::CFBoolean::new(true);
    if let Some(window) = super::ax::host_window_element(target) {
        unsafe { window.set_attribute_value(&key, yes) };
    }
}

fn write_front(pid: i32) {
    super::catch::note_ours(pid);
    let key = objc2_core_foundation::CFString::from_static_str("AXFrontmost");
    let yes = objc2_core_foundation::CFBoolean::new(true);
    unsafe { super::ax::application(pid).set_attribute_value(&key, yes) };
}

/// Make the loan's window main and its app frontmost, and keep the window
/// where it was. The caller holds the process's input gate, so the writes
/// here skip it. `go` says the loan may go on.
///
/// The AX writes focus this window only: NSRunningApplication activation
/// can make a window manager bring the app onto the user's workspace. Even
/// so, AeroSpace refreshes when an app activates, and that refresh lays
/// out the user's workspaces before it reads the claim file. An app it has
/// never seen in front, such as an accessory app, gets its focused window
/// filed in the user's focused workspace there, and laid out on their
/// screen before AeroSpace lets go of it as claimed (issue #121). Touching
/// the claim file starts a refresh that reads the claims first, and that
/// one replaces the refresh for the activation. If the window moves all
/// the same, it goes back to where it was before anything is pressed;
/// claimed, AeroSpace leaves it alone from then on.
///
/// Some apps take the AXFrontmost write and stay behind, as Dia does
/// (issue #255). After 200 ms the loan activates such an app through
/// NSRunningApplication, with the loan's window already main, and touches
/// the claim file again for that activation.
///
/// A window already main in the app in front, as after an earlier loan of
/// the same grant, needs none of this: nothing activates, so no window
/// manager lays anything out.
pub fn come_forward(target: WindowTarget, go: impl Fn() -> bool) -> Result<(), &'static str> {
    use agent_screen_model::real_click::{ForwardStep, forward_step};
    if already_forward(target) {
        return if go() {
            Ok(())
        } else {
            Err("the approval ended before anything was pressed")
        };
    }
    let home = super::cg::window_bounds(target.window_id);
    let aerospace = super::app::is_running("bobko.aerospace");
    let element = super::ax::window_element(target);
    write_main(target);
    write_front(target.pid);
    let asked = std::time::Instant::now();
    let mut still = asked;
    // From the last request to come forward: the AX write, then an
    // activation if the app took the write and stayed behind.
    let mut since = asked;
    let mut activated = false;
    loop {
        if !go() {
            return Err("the approval ended before anything was pressed");
        }
        if aerospace && since.elapsed() < TOUCHING {
            super::claims::touch();
        }
        if super::app::frontmost_pid() != Some(target.pid) {
            match forward_step(asked.elapsed(), activated) {
                ForwardStep::Wait => {}
                ForwardStep::Activate => {
                    // Dia takes AXFrontmost and stays behind (#255). AXMain
                    // came first, so the activation brings the agent's
                    // window, not one of the user's.
                    activated = true;
                    since = std::time::Instant::now();
                    log::info!(
                        "input queue: pid {} ignored AXFrontmost; activating it",
                        target.pid
                    );
                    if !super::app::activate(target.pid) {
                        return Err("macOS refused to bring the app to the front");
                    }
                }
                ForwardStep::GiveUp => {
                    return Err("the app didn't come to the front");
                }
            }
        } else if !aerospace {
            return Ok(());
        } else if let Some(home) = home
            && super::cg::window_bounds(target.window_id) != Some(home)
        {
            log::info!(
                "input queue: window {} moved as its app came forward; putting it back",
                target.window_id
            );
            if !element
                .as_ref()
                .is_some_and(|w| super::ax::set_frame_holding_gate(w, home))
            {
                return Err("the window moved off the Agent Display and couldn't be put back");
            }
            still = std::time::Instant::now();
        } else if since.elapsed() >= TOUCHING && still.elapsed() >= SETTLED {
            return Ok(());
        }
        if since.elapsed() > SETTLE_LIMIT {
            return Err("a window manager kept moving the window off the Agent Display");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// A loan's focus step alone, for `debugLoanFocus`: whether the window
/// moved while its app came forward, whether it was back once the step
/// returned and stayed for `watch`, and whether other windows moved. The
/// app that was in front comes back afterwards. Refused, with nothing
/// sent, when another display kept its App Turn.
pub fn debug_forward(
    target: WindowTarget,
    watch: Duration,
) -> Result<serde_json::Value, &'static str> {
    let Ok(_turn) = super::app_turn::hold(target.pid, 0, What::Loan) else {
        return Err("another Agent Display kept sending input to the app; nothing was sent");
    };
    let before = super::cg::window_bounds(target.window_id);
    let others = |frames: Vec<(u32, i64, crate::model::Rect)>| {
        frames
            .into_iter()
            .filter(|(id, layer, _)| *layer == 0 && *id != target.window_id)
            .map(|(id, _, frame)| (id, frame))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let others_before = others(super::cg::on_screen_frames());
    let front = super::app::frontmost_pid();
    let start = std::time::Instant::now();
    let moved = std::sync::Mutex::new((None::<u64>, 0_u32));
    let watcher = std::sync::atomic::AtomicBool::new(true);
    let (came, ready_at, moved_after) = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut away = false;
            while watcher.load(Ordering::Relaxed) {
                let off = super::cg::window_bounds(target.window_id) != before;
                if off && !away {
                    let mut m = moved.lock().unwrap();
                    m.0.get_or_insert(start.elapsed().as_millis() as u64);
                    m.1 += 1;
                }
                away = off;
                thread::sleep(Duration::from_millis(2));
            }
        });
        let came = come_forward(target, || true);
        let ready_at = start.elapsed().as_millis() as u64;
        let mut moved_after = None;
        while start.elapsed() < watch {
            if moved_after.is_none() && super::cg::window_bounds(target.window_id) != before {
                moved_after = Some(start.elapsed().as_millis() as u64);
            }
            thread::sleep(Duration::from_millis(5));
        }
        watcher.store(false, Ordering::Relaxed);
        (came, ready_at, moved_after)
    });
    let after = super::cg::window_bounds(target.window_id);
    let mut others_after = others(super::cg::on_screen_frames());
    let changed: Vec<u32> = others_before
        .iter()
        .filter(|(id, frame)| others_after.remove(*id).is_some_and(|f| f != **frame))
        .map(|(id, _)| *id)
        .collect();
    if let Some(front) = front.filter(|&p| p != target.pid) {
        write_front(front);
    }
    let (moved_at, trips) = *moved.lock().unwrap();
    Ok(serde_json::json!({
        "before": before.map(|r| [r.x, r.y, r.width, r.height]),
        "after": after.map(|r| [r.x, r.y, r.width, r.height]),
        "came": came.err(),
        "readyAtMs": ready_at,
        "movedAtMs": moved_at,
        "trips": trips,
        "movedAfterReadyMs": moved_after,
        "othersChanged": changed,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Nothing was pressed.
    Refused(&'static str),
    /// Stopped partway; the button the loan pressed was let go.
    Stopped(&'static str),
}

struct Poster {
    source: Option<objc2_core_foundation::CFRetained<CGEventSource>>,
    flags: CGEventFlags,
}

impl Poster {
    fn event(&self, kind: CGEventType, at: (f64, f64)) -> Option<CFRetained<CGEvent>> {
        self.mouse(kind, at, CGMouseButton::Left, 1)
    }

    /// A mouse event of `button`; a press or release carries click state
    /// `state`, 2 for the second press of a double click.
    fn mouse(
        &self,
        kind: CGEventType,
        at: (f64, f64),
        button: CGMouseButton,
        state: i64,
    ) -> Option<CFRetained<CGEvent>> {
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            kind,
            CGPoint::new(at.0, at.1),
            button,
        )?;
        CGEvent::set_flags(Some(&event), self.flags);
        CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
        if matches!(
            kind,
            CGEventType::LeftMouseDown
                | CGEventType::LeftMouseUp
                | CGEventType::RightMouseDown
                | CGEventType::RightMouseUp
                | CGEventType::OtherMouseDown
                | CGEventType::OtherMouseUp
        ) {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventClickState,
                state,
            );
        }
        Some(event)
    }

    fn post(&self, kind: CGEventType, at: (f64, f64)) -> bool {
        self.send(self.event(kind, at))
    }

    fn send(&self, event: Option<CFRetained<CGEvent>>) -> bool {
        let Some(event) = event else {
            return false;
        };
        super::ime::note_posted();
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        true
    }
}

/// Allocate the release before pressing, and keep it armed through unwinds.
/// A physical button the user just pressed is theirs to release. Always posts
/// at the last verified `self.at` (never at an unverified live cursor that
/// may have moved over a Protected App).
struct Release {
    event: CFRetained<CGEvent>,
    at: (f64, f64),
    pressed: bool,
    /// The button's bit in USER_DOWN.
    button: u8,
}

impl Drop for Release {
    fn drop(&mut self) {
        if self.pressed && buttons().should_release_synthetic(self.button) {
            CGEvent::set_location(Some(&self.event), CGPoint::new(self.at.0, self.at.1));
            super::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.event));
        }
    }
}

/// While a loan works in an app: the guard that gives the front back to
/// the user's app, and the one that keeps the cursor off Agent Displays,
/// leave it alone until this drops.
struct Holding;

impl Holding {
    fn new(pid: i32) -> Self {
        let _guard = POINTER_OWNERSHIP.lock().unwrap_or_else(|e| e.into_inner());
        HOLDING.store(pid, Ordering::SeqCst);
        Holding
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        let _guard = POINTER_OWNERSHIP.lock().unwrap_or_else(|e| e.into_inner());
        HOLDING.store(0, Ordering::SeqCst);
    }
}

fn secure_blocked() -> bool {
    !crate::autonomy::unrestricted() && super::ime::secure_input()
}

/// Input the user holds, or secure input: a loan may not start.
fn inputs_busy() -> Option<&'static str> {
    if secure_blocked() {
        return Some("secure input is on, as for a password field");
    }
    let held = user_button_down()
        || (0..3).any(|button| unsafe {
            CGEventSourceButtonState(CGEventSourceStateID::CombinedSessionState, button)
        })
        || unsafe { CGEventSourceFlagsState(CGEventSourceStateID::CombinedSessionState) }.0
            & (CGEventFlags::MaskShift
                | CGEventFlags::MaskControl
                | CGEventFlags::MaskAlternate
                | CGEventFlags::MaskCommand)
                .0
            != 0;
    held.then_some("a mouse button or modifier is already held")
}

/// The pace of a drag with the user's pointer, after its window came
/// forward. The pointer rests on the press point for a frame, so the app
/// there sees it arrive before the press.
const HOVER: Duration = Duration::from_millis(16);
/// The button stays down this long before the first move: apps that read
/// the session's button state, as Chromium does, see it held.
const PRESS_HOLD: Duration = Duration::from_millis(30);
/// Between two moves: about two moves per frame, which the app coalesces.
const STEP_GAP: Duration = Duration::from_millis(8);
/// After the release, before the loan ends and anything else may move the
/// front app, so the drop reaches its window first.
const AFTER_RELEASE: Duration = Duration::from_millis(40);
/// How long a drag between windows waits, once past the drag threshold,
/// for the source to start its system drag session. The session follows
/// the real pointer, so moves made before it starts carry nothing.
const SESSION_WAIT: Duration = Duration::from_millis(500);

/// How many drags the system drag pasteboard has carried: a source that
/// starts a system drag session writes its items there first. The loan's
/// thread has no autorelease pool of its own, so the read gets one.
fn drag_board() -> isize {
    objc2::rc::autoreleasepool(|_| {
        unsafe {
            objc2_app_kit::NSPasteboard::pasteboardWithName(objc2_app_kit::NSPasteboardNameDrag)
        }
        .changeCount()
    })
}

/// Drag from `from` to `to`, global points, with the user's pointer, from
/// `target`'s window to `drop`, framed `drop_frame`, which may be a window
/// of another app. The pointer is over the drop window for
/// `real_drag::OVER_DROP_MS` before the release, so a web page there has
/// heard the drag and answered. `go`
/// is checked before every event, with the user's touch: a loan the queue
/// stopped, or a window that left the display, ends it. It gets exactly
/// `from` at the press and exactly `to` at the release. The button goes up
/// before this returns, however it ends.
#[allow(clippy::too_many_arguments)]
pub fn drag(
    target: WindowTarget,
    drop: WindowTarget,
    drop_frame: Rect,
    from: (f64, f64),
    to: (f64, f64),
    flags: CGEventFlags,
    go: impl Fn((f64, f64)) -> bool,
    can_escape: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    let began = std::time::Instant::now();
    let checks = std::cell::Cell::new((0u32, Duration::ZERO));
    let allowed = |at| {
        let t = std::time::Instant::now();
        let ok = go(at) && !touched() && !secure_blocked();
        let (n, spent) = checks.get();
        checks.set((n + 1, spent + t.elapsed()));
        ok
    };
    const BEFORE_PRESS: &str = "nothing was pressed: before the press, the approval ended, the user used their pointer or keyboard, secure input came on, or a window moved or now covers the drag's start or end";
    if !allowed(from) {
        return Outcome::Refused(BEFORE_PRESS);
    }
    // A click on an app in the background only brings it forward, and the
    // page never sees the press: the app comes to the front first. The
    // grant's end puts the user's app back.
    let _holding = Holding::new(target.pid);
    if let Err(why) = come_forward(target, || allowed(from)) {
        return Outcome::Refused(why);
    }
    let forward = began.elapsed();
    if !poster.post(CGEventType::MouseMoved, from) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !allowed(from) || super::app::frontmost_pid() != Some(target.pid) {
        return Outcome::Refused(BEFORE_PRESS);
    }
    let Some(up) = poster.event(CGEventType::LeftMouseUp, from) else {
        return Outcome::Refused("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up,
        at: from,
        pressed: false,
        button: LEFT,
    };
    // Only a drag between windows needs a system drag session.
    let between = drop != target;
    let board = between.then(drag_board);
    if !poster.post(CGEventType::LeftMouseDown, from) {
        return Outcome::Refused("the press could not be created");
    }
    release.pressed = true;
    let pressed = began.elapsed();
    thread::sleep(PRESS_HOLD);
    let points = agent_screen_model::real_drag::travel(from, to, drop_frame);
    let mut over: Option<std::time::Instant> = None;
    let wait_after = between
        .then(|| agent_screen_model::real_drag::session_step(from, &points))
        .flatten();
    let mut session: Option<Duration> = None;
    let mut at = from;
    let mut stopped = None;
    for (i, &next) in points.iter().enumerate() {
        if super::app::frontmost_pid() != Some(target.pid) {
            stopped = Some("the foreground app changed");
            break;
        }
        if !allowed(next) {
            stopped = Some(if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval or target geometry changed"
            });
            break;
        }
        if !poster.post(CGEventType::LeftMouseDragged, next) {
            stopped = Some("a drag event could not be created");
            break;
        }
        at = next;
        release.at = at;
        if over.is_none() && drop_frame.contains(at) {
            over = Some(std::time::Instant::now());
        }
        thread::sleep(STEP_GAP);
        if session.is_none()
            && let Some(board) = board
        {
            // Past the threshold, the rest of the travel waits for the
            // session, which may take the source a moment to start.
            let limit = if wait_after == Some(i) {
                SESSION_WAIT
            } else {
                Duration::ZERO
            };
            let waiting = std::time::Instant::now();
            loop {
                if drag_board() != board {
                    session = Some(began.elapsed() - pressed);
                    break;
                }
                if waiting.elapsed() >= limit || touched() {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
    let travelled = began.elapsed();
    if stopped.is_none() {
        let so_far = over.map_or(0, |t| t.elapsed().as_millis() as u64);
        let rest = agent_screen_model::real_drag::rest_before_release(so_far);
        thread::sleep(Duration::from_millis(rest));
    }
    if stopped.is_none() && (!allowed(at) || super::app::frontmost_pid() != Some(target.pid)) {
        stopped = Some("the approval ended before release");
    }
    // If the drag aborted, cancel any active drag session with Escape directed
    // ONLY to `target.pid` via `CGEvent::post_to_pid` while `!touched()`,
    // `!secure_blocked()`, and `can_escape()`. Then ALWAYS pick a verified
    // unprotected release point — even if `touched()` fired (the user may have
    // moved the pointer over a Protected App or pressed a key while the pointer
    // sat over a newly protected destination). If every active display is
    // covered by unapproved Protected Apps, deliver the release only directly to
    // `target.pid` when unprotected, or suppress global HID release.
    if stopped.is_some() {
        if !touched()
            && !secure_blocked()
            && can_escape()
            && super::app::frontmost_pid() == Some(target.pid)
            && super::input::server_front() == target.pid
        {
            let esc_down = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, true);
            let esc_up = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, false);
            if let (Some(esc_down), Some(esc_up)) = (esc_down, esc_up)
                && !touched()
                && !secure_blocked()
                && can_escape()
                && super::app::frontmost_pid() == Some(target.pid)
                && super::input::server_front() == target.pid
            {
                for esc in [&esc_down, &esc_up] {
                    CGEvent::set_integer_value_field(
                        Some(esc),
                        CGEventField::EventSourceUserData,
                        TAG,
                    );
                    super::ime::note_posted();
                    CGEvent::post_to_pid(target.pid, Some(esc));
                }
            }
        }
        let live_at = if touched() {
            cursor_location().unwrap_or(release.at)
        } else {
            release.at
        };
        match find_safe_release(live_at) {
            Some(safe_at) => {
                if !touched() && safe_at != release.at {
                    let _ = poster.post(CGEventType::LeftMouseDragged, safe_at);
                }
                release.at = safe_at;
            }
            None => {
                if !secure_blocked() && can_escape() {
                    CGEvent::set_location(Some(&release.event), CGPoint::new(from.0, from.1));
                    CGEvent::set_integer_value_field(
                        Some(&release.event),
                        CGEventField::EventSourceUserData,
                        TAG,
                    );
                    super::ime::note_posted();
                    CGEvent::post_to_pid(target.pid, Some(&release.event));
                }
                release.pressed = false;
                log::warn!(
                    "input queue: drag abort found no unprotected release point on any display; avoiding global mouse-up over protected destination"
                );
            }
        }
    }
    std::mem::drop(release);
    let released = began.elapsed();
    let over_ms = over.map_or(0, |t| t.elapsed().as_millis());
    thread::sleep(AFTER_RELEASE);
    let (count, spent) = checks.get();
    let ms = |d: Duration| d.as_millis();
    log::info!(
        "input queue: drag of {:.0} pt took {} ms: window forward {} ms, press at {} ms, {} moves until {} ms, release at {} ms after {over_ms} ms over the drop window; {count} checks took {} ms; {}",
        (to.0 - from.0).hypot(to.1 - from.1),
        ms(began.elapsed()),
        ms(forward),
        ms(pressed),
        points.len(),
        ms(travelled),
        ms(released),
        ms(spent),
        match (between, session) {
            (false, _) => "within one window".to_string(),
            (true, Some(after)) => format!("drag session began {} ms after the press", ms(after)),
            (true, None) => "no drag session seen".to_string(),
        }
    );
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}

/// One complete click at `at`, global points, with the user's pointer
/// (ADR 0013, "Clicks"): the window comes forward as for a drag, the
/// pointer goes to the point, and each press is released before the next.
/// `go` is checked before every event, with the user's touch, secure input
/// and the app still in front; `still`, that the element at the point is
/// the one the agent aimed at, once the window is forward. Every button
/// pressed goes up before this returns, however it ends. A press that has
/// to stop goes up where `find_safe_release` says, never over Agent
/// Screen's own windows or a Protected App; with no such point, the
/// release goes to the target's process alone when `can_post_to_target`.
#[allow(clippy::too_many_arguments)]
pub fn click_at(
    target: WindowTarget,
    at: (f64, f64),
    click: real_click::Click,
    flags: CGEventFlags,
    go: impl Fn((f64, f64)) -> bool,
    still: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    let (button, bit, down, up, dragged) = match click.button {
        real_click::Button::Left => (
            CGMouseButton::Left,
            LEFT,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
        ),
        real_click::Button::Right => (
            CGMouseButton::Right,
            RIGHT,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
        ),
        real_click::Button::Middle => (
            CGMouseButton::Center,
            OTHER,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
        ),
    };
    let pid = target.pid;
    let front = || super::app::frontmost_pid() == Some(pid);
    let allowed = |at| go(at) && !touched() && !secure_blocked();
    if !allowed(at) {
        return Outcome::Refused("the approval ended before the click");
    }
    // An app in the background takes a click as a click on its window to
    // bring it forward: the app comes to the front first. The grant's end
    // puts the user's app back.
    let _holding = Holding::new(pid);
    if let Err(why) = come_forward(target, || allowed(at)) {
        return Outcome::Refused(why);
    }
    // Under AeroSpace the window takes a second to settle: a list could
    // reorder meanwhile. The element at the point is checked once more.
    if !still() {
        return Outcome::Refused(real_click::CONTENT_CHANGED);
    }
    let mut release: Option<Release> = None;
    let mut pressed = false;
    for event in click.events() {
        if !allowed(at) || !front() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else if !front() {
                "the foreground app changed"
            } else {
                "the approval or target geometry changed"
            };
            if let Some(held) = release.as_mut().filter(|held| held.pressed) {
                // The point may now be under Agent Screen's own window or a
                // Protected App: the button goes up where it is safe.
                let live_at = if touched() {
                    cursor_location().unwrap_or(held.at)
                } else {
                    held.at
                };
                match find_safe_release(live_at) {
                    Some(safe_at) => {
                        if !touched() && safe_at != held.at {
                            let _ = poster.send(poster.mouse(dragged, safe_at, button, 1));
                        }
                        held.at = safe_at;
                    }
                    None => {
                        if !secure_blocked() && can_post_to_target() {
                            super::ime::note_posted();
                            CGEvent::post_to_pid(pid, Some(&held.event));
                        }
                        held.pressed = false;
                        log::warn!(
                            "input queue: click abort found no safe release point on any display; avoiding a global mouse-up"
                        );
                    }
                }
            }
            drop(release.take());
            return if pressed {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        match event {
            Event::Move => {
                if !poster.post(CGEventType::MouseMoved, at) {
                    return Outcome::Refused("the mouse event could not be created");
                }
                thread::sleep(Duration::from_millis(60));
            }
            Event::Down(state) => {
                let Some(event) = poster.mouse(up, at, button, state) else {
                    let why = "the release event could not be created before pressing";
                    return if pressed {
                        Outcome::Stopped(why)
                    } else {
                        Outcome::Refused(why)
                    };
                };
                let held = release.insert(Release {
                    event,
                    at,
                    pressed: false,
                    button: bit,
                });
                if !poster.send(poster.mouse(down, at, button, state)) {
                    return if pressed {
                        Outcome::Stopped("the press could not be created")
                    } else {
                        Outcome::Refused("the press could not be created")
                    };
                }
                held.pressed = true;
                pressed = true;
                thread::sleep(Duration::from_millis(real_click::HOLD_MS));
            }
            Event::Up(_) => {
                drop(release.take());
                thread::sleep(Duration::from_millis(real_click::GAP_MS));
            }
        }
    }
    Outcome::Done
}

/// How long a menu gets to open, or a submenu to show, after the click or
/// hover that opens it.
const MENU_OPENS: Duration = Duration::from_millis(1000);

/// The frame of an open menu. A closed one reports none, or no size.
fn open_frame(menu: &super::ax::Element) -> Option<Rect> {
    super::ax::frame(menu).filter(|f| f.width > 0.0 && f.height > 0.0)
}

/// The frame of a menu open on the Agent Display. A closed submenu of an
/// Electron app reports a 10×10 frame at the main screen's bottom left,
/// so a size alone doesn't say it opened (#39).
fn open_on(menu: &super::ax::Element, area: Rect) -> Option<Rect> {
    open_frame(menu).filter(|f| menu_press::on_display(*f, area))
}

/// Close whatever the loan opened, with accessibility: never a key.
fn close_menu(title: &super::ax::Element) {
    let Some(menu) = super::ax::submenu(title) else {
        return;
    };
    if open_frame(&menu).is_none() {
        return;
    }
    let cancel = objc2_core_foundation::CFString::from_static_str("AXCancel");
    // The loan holds the process's input gate, so this skips it.
    let error = unsafe { menu.perform_action(&cancel) };
    log::info!("input queue: closed the menu with AXCancel ({error:?})");
}

/// Where the Agent Display's menu bar shows `title`, read from where
/// accessibility places it on its own screen.
fn title_on_display(title: &super::ax::Element, area: Rect) -> Option<(f64, f64)> {
    let frame = super::ax::frame(title)?;
    let screen = super::cg::active_displays()
        .into_iter()
        .map(super::cg::display_bounds)
        .find(|b| b.contains(frame.mid()))?;
    let at = menu_press::title_point(frame, screen, area);
    log::info!(
        "input queue: menu bar title at {frame:?} on screen {screen:?}; on the display at {at:?}"
    );
    at
}

/// Whether `pid`'s menu bar title `name` is what the screen shows at `at`.
fn title_there(pid: i32, name: &str, at: (f64, f64)) -> bool {
    let seen = super::ax::on_screen_at(at);
    let ok = seen.as_ref().is_some_and(|(owner, element)| {
        *owner == pid
            && super::ax::string_attribute(element, "AXRole").as_deref() == Some("AXMenuBarItem")
            && super::ax::string_attribute(element, "AXTitle").as_deref() == Some(name)
    });
    if !ok {
        log::debug!(
            "input queue: at {at:?} the screen shows {:?}",
            seen.map(|(owner, e)| (
                owner,
                super::ax::string_attribute(&e, "AXRole"),
                super::ax::string_attribute(&e, "AXTitle")
            ))
        );
    }
    ok
}

/// Choose an item of `target`'s app's menu bar with the user's pointer
/// (ADR 0013, "Menu items of Electron apps"): a real click on the title on
/// the Agent Display's own menu bar, then on the item in the menu that
/// opens there. Electron then sees a mouse event, not a shortcut (#39).
/// `path` runs from the menu bar title down to the item, as
/// `ax::menu_bar_path` gives it. `go` is checked before every event, with
/// the user's touch, the app still in front and the menu still open. No
/// key is ever sent; a menu left open on any stop closes with AXCancel.
/// A press that has to stop while its button is down closes the menu
/// first, so the release picks nothing, then goes up where
/// `find_safe_release` says, never over Agent Screen's own windows or a
/// Protected App; with no such point it goes to the app alone, when
/// `can_post_to_target` allows.
pub fn pick_menu_item(
    target: WindowTarget,
    area: Rect,
    path: &[(usize, String)],
    go: impl Fn((f64, f64)) -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    if path.len() < 2 {
        return Outcome::Refused("the item is not in a menu of the app's menu bar");
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags: CGEventFlags(0),
    };
    let pid = target.pid;
    let front = || super::app::frontmost_pid() == Some(pid);
    let allowed = |at| go(at) && !touched() && !secure_blocked();
    let why_not = |at| {
        if touched() {
            "the user moved the mouse or pressed a key"
        } else if !front() {
            "the foreground app changed"
        } else if !allowed(at) {
            "the approval or the display changed"
        } else {
            "the menu closed"
        }
    };
    if !allowed(area.mid()) {
        return Outcome::Refused("the approval ended before the click");
    }
    let _holding = Holding::new(pid);
    if let Err(why) = come_forward(target, || allowed(area.mid())) {
        return Outcome::Refused(why);
    }
    let Some(items) = super::ax::menu_bar_elements(pid, path) else {
        return Outcome::Refused("the menu item is no longer where it was in the app's menu bar");
    };
    let title = &items[0];
    let Some(at) = title_on_display(title, area) else {
        return Outcome::Refused("the menu bar title has no place on the Agent Display's menu bar");
    };
    // The menu bar shows the app in front. It may also hide until the
    // pointer reaches the top of the screen: wait for the title to show.
    if !poster.post(CGEventType::MouseMoved, at) {
        return Outcome::Refused("the mouse event could not be created");
    }
    let asked = std::time::Instant::now();
    loop {
        if !allowed(at) || !front() {
            return Outcome::Refused(why_not(at));
        }
        if title_there(pid, &path[0].1, at) {
            break;
        }
        if asked.elapsed() > MENU_OPENS {
            return Outcome::Refused(
                "the Agent Display's menu bar didn't show the app's menus, as when Displays have separate Spaces is off",
            );
        }
        thread::sleep(Duration::from_millis(30));
    }
    let mut pointer = at;
    let stop = |why: &'static str| {
        close_menu(title);
        Outcome::Stopped(why)
    };
    let abort = Abort {
        pid,
        close: &|| close_menu(title),
        find_safe_release: &find_safe_release,
        can_post_to_target: &can_post_to_target,
    };
    if let Err(why) = click(&poster, at, &allowed, &front, &abort) {
        return stop(why);
    }
    // Each level: the menu opens on the display, then the pointer goes to
    // the next item. Into a submenu it moves across first, so it doesn't
    // cross its menu's other items, which would close the submenu.
    let mut menu_of = title.clone();
    for (depth, item) in items.iter().enumerate().skip(1) {
        let Some(menu) = super::ax::submenu(&menu_of) else {
            return stop("the menu has no items");
        };
        let opened = std::time::Instant::now();
        let frame = loop {
            if !allowed(pointer) || !front() {
                return stop(why_not(pointer));
            }
            if let Some(frame) = open_on(&menu, area) {
                break frame;
            }
            if opened.elapsed() > MENU_OPENS {
                let seen = open_frame(&menu);
                log::info!("input queue: menu {depth} not open on {area:?}; it reports {seen:?}");
                return stop(if seen.is_some() {
                    "the menu opened outside the Agent Display"
                } else {
                    "the menu didn't open"
                });
            }
            thread::sleep(Duration::from_millis(20));
        };
        log::info!("input queue: menu {depth} open at {frame:?}, display {area:?}");
        let Some(spot) = super::ax::frame(item).filter(|f| menu_press::on_display(*f, area)) else {
            return stop("the menu item is not on the Agent Display");
        };
        let to = spot.mid();
        let corner = if depth == 1 {
            (pointer.0, to.1)
        } else {
            (to.0, pointer.1)
        };
        for leg in [corner, to] {
            if let Err(why) = glide(&poster, pointer, leg, |at| {
                allowed(at) && front() && open_on(&menu, area).is_some()
            }) {
                return stop(if why {
                    why_not(pointer)
                } else {
                    "a mouse event could not be created"
                });
            }
            pointer = leg;
        }
        if depth + 1 < items.len() {
            menu_of = item.clone();
            continue;
        }
        if open_on(&menu, area).is_none() {
            return stop("the menu closed");
        }
        if let Err(why) = click(&poster, to, &allowed, &front, &abort) {
            return stop(why);
        }
    }
    // The chosen item blinks before its menu goes away.
    let clicked = std::time::Instant::now();
    while super::ax::submenu(title).is_some_and(|m| open_frame(&m).is_some()) {
        if clicked.elapsed() > MENU_OPENS {
            return stop("the menu stayed open after the click, so the item didn't take it");
        }
        thread::sleep(Duration::from_millis(30));
    }
    Outcome::Done
}

/// How a menu click that has to stop while its button is down ends.
struct Abort<'a> {
    pid: i32,
    /// Closes the open menu, so the release picks nothing.
    close: &'a dyn Fn(),
    find_safe_release: &'a dyn Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: &'a dyn Fn() -> bool,
}

/// One click at `at`. The button goes up however this ends: at `at` when
/// the point is still allowed after the hold, else as `abort` says.
fn click(
    poster: &Poster,
    at: (f64, f64),
    allowed: &dyn Fn((f64, f64)) -> bool,
    front: &dyn Fn() -> bool,
    abort: &Abort,
) -> Result<(), &'static str> {
    let why = || {
        if touched() {
            "the user moved the mouse or pressed a key"
        } else {
            "the approval, the display or the front app changed"
        }
    };
    if !allowed(at) || !front() {
        return Err(why());
    }
    let Some(up) = poster.event(CGEventType::LeftMouseUp, at) else {
        return Err("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up,
        at,
        pressed: false,
        button: LEFT,
    };
    if !poster.post(CGEventType::LeftMouseDown, at) {
        return Err("the press could not be created");
    }
    release.pressed = true;
    thread::sleep(Duration::from_millis(50));
    // The point may have gone under Agent Screen's own window or a
    // Protected App, or the approval ended, while the button was down.
    if !allowed(at) || !front() {
        let stopped = why();
        (abort.close)();
        let live_at = if touched() {
            cursor_location().unwrap_or(at)
        } else {
            at
        };
        match (abort.find_safe_release)(live_at) {
            Some(safe_at) => {
                if !touched() && safe_at != at {
                    let _ = poster.post(CGEventType::LeftMouseDragged, safe_at);
                }
                release.at = safe_at;
            }
            None => {
                if !secure_blocked() && (abort.can_post_to_target)() {
                    super::ime::note_posted();
                    CGEvent::post_to_pid(abort.pid, Some(&release.event));
                }
                release.pressed = false;
                log::warn!(
                    "input queue: menu click abort found no safe release point on any display; avoiding a global mouse-up"
                );
            }
        }
        drop(release);
        return Err(stopped);
    }
    drop(release);
    thread::sleep(Duration::from_millis(30));
    Ok(())
}

/// Move the pointer from `from` to `to` in small steps, checking `ok`
/// before each. Err(true) when `ok` stopped it, Err(false) when an event
/// could not be made.
fn glide(
    poster: &Poster,
    from: (f64, f64),
    to: (f64, f64),
    ok: impl Fn((f64, f64)) -> bool,
) -> Result<(), bool> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = ((dx.hypot(dy) / (STEP * 2.0)).ceil() as usize).clamp(1, 200);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let at = (from.0 + dx * t, from.1 + dy * t);
        if !ok(at) {
            return Err(true);
        }
        if !poster.post(CGEventType::MouseMoved, at) {
            return Err(false);
        }
        thread::sleep(Duration::from_millis(8));
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

/// Guard that releases a held synthetic key on drop.
struct ReleaseKey {
    event: CFRetained<CGEvent>,
    pressed: bool,
}

impl Drop for ReleaseKey {
    fn drop(&mut self) {
        if self.pressed {
            super::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.event));
        }
    }
}

fn direct_button(
    button: real_click::Button,
) -> (CGMouseButton, u8, CGEventType, CGEventType, CGEventType) {
    match button {
        real_click::Button::Left => (
            CGMouseButton::Left,
            LEFT,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
        ),
        real_click::Button::Right => (
            CGMouseButton::Right,
            RIGHT,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
        ),
        real_click::Button::Middle => (
            CGMouseButton::Center,
            OTHER,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
        ),
    }
}

/// Direct click at global point `at` on a physical User Display without
/// requiring a single target window to come forward first (so system dialogs,
/// menu bar items, Dock icons and normal windows all receive the click).
pub fn direct_click(
    at: (f64, f64),
    click: real_click::Click,
    flags: CGEventFlags,
    go: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the click");
    }
    let (button, bit, down, up, _) = direct_button(click.button);
    let mut release: Option<Release> = None;
    let mut pressed = false;
    for event in click.events() {
        if !allowed() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            };
            drop(release.take());
            return if pressed {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        match event {
            Event::Move => {
                if !poster.post(CGEventType::MouseMoved, at) {
                    return Outcome::Refused("the mouse event could not be created");
                }
                thread::sleep(HOVER);
            }
            Event::Down(state) => {
                let Some(event) = poster.mouse(up, at, button, state) else {
                    let why = "the release event could not be created before pressing";
                    return if pressed {
                        Outcome::Stopped(why)
                    } else {
                        Outcome::Refused(why)
                    };
                };
                let held = release.insert(Release {
                    event,
                    at,
                    pressed: false,
                    button: bit,
                });
                if !poster.send(poster.mouse(down, at, button, state)) {
                    return if pressed {
                        Outcome::Stopped("the press could not be created")
                    } else {
                        Outcome::Refused("the press could not be created")
                    };
                }
                held.pressed = true;
                pressed = true;
                thread::sleep(Duration::from_millis(real_click::HOLD_MS));
            }
            Event::Up(_) => {
                drop(release.take());
                thread::sleep(Duration::from_millis(real_click::GAP_MS));
            }
        }
    }
    Outcome::Done
}

/// Direct pointer move to global point `at` on a physical User Display.
pub fn direct_move(at: (f64, f64), flags: CGEventFlags, go: impl Fn() -> bool) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the move");
    }
    if !poster.post(CGEventType::MouseMoved, at) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    Outcome::Done
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragPhase {
    Start,
    Step,
    Release,
}

/// Direct drag from `from` to `to` (global points) on a physical User Display.
/// `go_at(point, phase)` re-verifies authorization and live hit-testing before
/// moving/pressing at `from` (`DragPhase::Start`), before intermediate drag
/// steps (`DragPhase::Step`), and at the destination both before the final
/// drag step and right after its sleep before releasing (`DragPhase::Release`).
#[allow(clippy::too_many_arguments)]
pub fn direct_drag(
    from: (f64, f64),
    to: (f64, f64),
    button: real_click::Button,
    flags: CGEventFlags,
    source_pid: Option<i32>,
    go_at: impl Fn((f64, f64), DragPhase) -> bool,
    can_escape: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    verify_safe_release: impl Fn((f64, f64)) -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    let allowed =
        |pt: (f64, f64), phase: DragPhase| go_at(pt, phase) && !touched() && !secure_blocked();
    if !allowed(from, DragPhase::Start) {
        return Outcome::Refused("the approval ended before the drag");
    }
    if !poster.post(CGEventType::MouseMoved, from) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !allowed(from, DragPhase::Start) {
        return Outcome::Refused("the approval ended before the drag");
    }
    let (cg_button, bit, down, up, dragged) = direct_button(button);
    let Some(up_event) = poster.mouse(up, from, cg_button, 1) else {
        return Outcome::Refused("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up_event,
        at: from,
        pressed: false,
        button: bit,
    };
    if !poster.send(poster.mouse(down, from, cg_button, 1)) {
        return Outcome::Refused("the press could not be created");
    }
    release.pressed = true;
    thread::sleep(PRESS_HOLD);
    let dist = (to.0 - from.0).hypot(to.1 - from.1);
    let steps = ((dist / 8.0).ceil() as usize).clamp(4, 120);
    let mut stopped = None;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let next = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        let phase = if i == steps {
            DragPhase::Release
        } else {
            DragPhase::Step
        };
        if !allowed(next, phase) {
            stopped = Some(if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            });
            break;
        }
        if !poster.send(poster.mouse(dragged, next, cg_button, 1)) {
            stopped = Some("a drag event could not be created");
            break;
        }
        release.at = next;
        thread::sleep(STEP_GAP);
    }
    if stopped.is_none() && !allowed(release.at, DragPhase::Release) {
        stopped = Some(if touched() {
            "the user moved the mouse or pressed a key"
        } else {
            "the approval ended before release"
        });
    }
    if stopped.is_some() {
        if let Some(src_pid) = source_pid
            && !touched()
            && !secure_blocked()
            && can_escape()
            && super::app::frontmost_pid() == Some(src_pid)
            && super::input::server_front() == src_pid
        {
            let esc_down = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, true);
            let esc_up = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, false);
            if let (Some(esc_down), Some(esc_up)) = (esc_down, esc_up)
                && !touched()
                && !secure_blocked()
                && can_escape()
                && super::app::frontmost_pid() == Some(src_pid)
                && super::input::server_front() == src_pid
            {
                for esc in [&esc_down, &esc_up] {
                    CGEvent::set_integer_value_field(
                        Some(esc),
                        CGEventField::EventSourceUserData,
                        TAG,
                    );
                    super::ime::note_posted();
                    CGEvent::post_to_pid(src_pid, Some(esc));
                }
            }
        }
        let live_at = if touched() {
            cursor_location().unwrap_or(release.at)
        } else {
            release.at
        };
        match find_safe_release(live_at) {
            Some(safe_at) => {
                if !touched() && safe_at != release.at {
                    let _ = poster.send(poster.mouse(dragged, safe_at, cg_button, 1));
                }
                if verify_safe_release(safe_at) {
                    release.at = safe_at;
                } else {
                    release.pressed = false;
                    log::warn!(
                        "input queue: direct drag abort target became unsafe before release; suppressing mouse-up"
                    );
                }
            }
            None => {
                release.pressed = false;
                log::warn!(
                    "input queue: direct drag abort found no unprotected off-destination release point on any display; suppressing mouse-up"
                );
            }
        }
    }
    drop(release);
    thread::sleep(AFTER_RELEASE);
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}

/// Direct scroll at global point `at` on a physical User Display.
pub fn direct_scroll(
    at: (f64, f64),
    delta: (f64, f64),
    flags: CGEventFlags,
    go: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source.clone()),
        flags,
    };
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the scroll");
    }
    if !poster.post(CGEventType::MouseMoved, at) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the scroll");
    }
    let dy = delta.1.round().clamp(-120.0, 120.0) as i32;
    let dx = delta.0.round().clamp(-120.0, 120.0) as i32;
    let Some(event) =
        CGEvent::new_scroll_wheel_event2(Some(&source), CGScrollEventUnit::Line, 2, dy, dx, 0)
    else {
        return Outcome::Refused("the scroll event could not be created");
    };
    CGEvent::set_location(Some(&event), CGPoint::new(at.0, at.1));
    CGEvent::set_flags(Some(&event), flags);
    CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
    super::ime::note_posted();
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    thread::sleep(Duration::from_millis(20));
    Outcome::Done
}

/// Direct Unicode text typing into whatever currently has focus on the
/// user's screen.
pub fn direct_type(text: &str, go: impl Fn() -> bool) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before typing");
    }
    let mut sent = 0usize;
    for ch in text.chars() {
        if !allowed() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            };
            return if sent > 0 {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        let special = match ch {
            '\n' | '\r' => Some(36u16),
            '\t' => Some(48u16),
            _ => None,
        };
        let mut units = [0u16; 2];
        let units = ch.encode_utf16(&mut units);
        for down in [true, false] {
            let Some(event) =
                CGEvent::new_keyboard_event(Some(&source), special.unwrap_or(0), down)
            else {
                continue;
            };
            CGEvent::set_flags(Some(&event), CGEventFlags::empty());
            if special.is_none() {
                unsafe {
                    CGEvent::keyboard_set_unicode_string(
                        Some(&event),
                        units.len() as _,
                        units.as_ptr(),
                    )
                };
            }
            CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
            super::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
            thread::sleep(Duration::from_millis(6));
        }
        sent += 1;
        thread::sleep(Duration::from_millis(8));
    }
    Outcome::Done
}

/// Direct key chord sequence into whatever currently has focus on the user's
/// screen.
pub fn direct_key(chords: &[crate::keychord::KeyChord], go: impl Fn() -> bool) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the key press");
    }
    for (sent, chord) in chords.iter().enumerate() {
        if !allowed() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            };
            return if sent > 0 {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        let flags = super::input::flags(chord.modifiers);
        let Some(up_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, false) else {
            return if sent > 0 {
                Outcome::Stopped("the release key event could not be created")
            } else {
                Outcome::Refused("the release key event could not be created")
            };
        };
        CGEvent::set_flags(Some(&up_event), flags);
        CGEvent::set_integer_value_field(Some(&up_event), CGEventField::EventSourceUserData, TAG);
        let mut release = ReleaseKey {
            event: up_event,
            pressed: false,
        };
        let Some(down_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, true) else {
            return if sent > 0 {
                Outcome::Stopped("the key event could not be created")
            } else {
                Outcome::Refused("the key event could not be created")
            };
        };
        CGEvent::set_flags(Some(&down_event), flags);
        CGEvent::set_integer_value_field(Some(&down_event), CGEventField::EventSourceUserData, TAG);
        super::ime::note_posted();
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&down_event));
        release.pressed = true;
        thread::sleep(Duration::from_millis(12));
        drop(release);
        thread::sleep(Duration::from_millis(12));
    }
    Outcome::Done
}

/// Hold one key chord for `duration_ms` on the user's screen, releasing it
/// early if the user touches input or the approval ends.
pub fn direct_hold_key(
    chord: crate::keychord::KeyChord,
    duration_ms: u64,
    go: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the key hold");
    }
    let flags = super::input::flags(chord.modifiers);
    let Some(up_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, false) else {
        return Outcome::Refused("the release key event could not be created");
    };
    CGEvent::set_flags(Some(&up_event), flags);
    CGEvent::set_integer_value_field(Some(&up_event), CGEventField::EventSourceUserData, TAG);
    let mut release = ReleaseKey {
        event: up_event,
        pressed: false,
    };
    let Some(down_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, true) else {
        return Outcome::Refused("the key event could not be created");
    };
    CGEvent::set_flags(Some(&down_event), flags);
    CGEvent::set_integer_value_field(Some(&down_event), CGEventField::EventSourceUserData, TAG);
    super::ime::note_posted();
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&down_event));
    release.pressed = true;
    let deadline = std::time::Instant::now()
        + Duration::from_millis(duration_ms.min(agent_screen_model::direct_input::MAX_HOLD_MS));
    let mut stopped = None;
    while std::time::Instant::now() < deadline {
        if !allowed() {
            stopped = Some(if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            });
            break;
        }
        let step = Duration::from_millis(16)
            .min(deadline.saturating_duration_since(std::time::Instant::now()));
        thread::sleep(step);
    }
    drop(release);
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_event_is_counted() {
        // Other tests note events too: the shared count only ever grows.
        let seq = user_input_seq();
        let here = noted_here();
        note_user_input();
        assert!(user_input_seq() > seq);
        assert_eq!(noted_here(), here + 1);
    }

    #[test]
    fn user_event_counts_every_kind() {
        // A move changes no button and ends no grant, and still counts.
        for kind in [CGEventType::MouseMoved, CGEventType::KeyDown] {
            let seq = user_input_seq();
            let here = noted_here();
            user_event(kind);
            assert!(user_input_seq() > seq);
            assert_eq!(noted_here(), here + 1);
        }
    }

    #[test]
    fn the_clock_never_reads_zero_and_never_goes_back() {
        let first = now_us();
        assert!(first >= 1);
        assert!(now_us() >= first);
    }

    #[test]
    fn the_observer_reports_idle_only_while_it_watches() {
        assert_eq!(observed_idle(false, 1_000_000, 1_002_000), None);
        assert_eq!(observed_idle(true, 1_000_000, 1_002_000), Some(0.002));
        assert_eq!(observed_idle(true, 1_000_000, 4_000_000), Some(3.0));
        // Never negative, should the clock be read before the store.
        assert_eq!(observed_idle(true, 2_000_000, 1_000_000), Some(0.0));
        // The unit tests run no observer.
        note_user_input();
        assert_eq!(observer_user_idle(), None);
    }

    #[test]
    fn a_new_observer_vouches_for_nothing_until_it_sees_an_event() {
        assert_eq!(observed_idle(true, 0, 9_000_000), None);
        assert_eq!(observed_idle(true, 8_999_000, 9_000_000), Some(0.001));
    }

    #[test]
    fn observer_lifecycle_preserves_early_events_and_invalidates_tokens_across_outages() {
        let obs = ObserverState::new();
        assert!(!obs.watching());
        assert_eq!(obs.token(), None);

        // First enable: an event delivered between `begin_enable` (before
        // `tap_enable`) and `publish_enabled` is NOT erased.
        let prep1 = obs.begin_enable();
        obs.record_input(1_000_000);
        assert!(obs.publish_enabled(prep1, true, 1_001_000));
        assert!(obs.watching());
        assert_eq!(obs.idle_at(1_005_000), Some(0.005));
        assert_eq!(obs.tapped_idle_at(0.001, 1_005_000), Some(0.005));
        let tok1 = obs.token().expect("watching has token");

        // Disable then recover: token strictly changes, so a borrow spanning
        // the outage cannot mistake the recovered tap for uninterrupted observation.
        obs.disable();
        assert!(!obs.watching());
        assert_eq!(obs.token(), None);
        assert_eq!(obs.tapped_idle_at(5.0, 2_000_000), None);
        let prep2 = obs.begin_enable();
        // No event since recovery -> `idle_at` is None, while `tapped_idle_at`
        // bounds idle from below by time watched uninterrupted (safe even if
        // Agent Screen posts reset raw HID to 0).
        assert!(obs.publish_enabled(prep2, true, 2_000_000));
        assert_eq!(obs.idle_at(2_000_000), None);
        assert_eq!(obs.tapped_idle_at(0.0, 5_000_000), Some(3.0));
        assert_eq!(obs.tapped_idle_at(10.0, 5_000_000), Some(10.0));
        let tok2 = obs.token().expect("recovered has token");
        assert_ne!(tok1, tok2);

        // Concurrent disable between `begin_enable` and `publish_enabled`:
        // `publish_enabled` must fail and never clobber the disable.
        let prep3 = obs.begin_enable();
        obs.disable();
        assert!(!obs.publish_enabled(prep3, true, 5_100_000));
        assert!(!obs.watching());
        assert_eq!(obs.token(), None);

        // `debug_down` cycle also invalidates the token and clears `last_us`.
        let prep4 = obs.begin_enable();
        obs.record_input(3_000_000);
        assert!(obs.publish_enabled(prep4, true, 3_001_000));
        let tok4 = obs.token().expect("live before debug_down");
        obs.set_debug_down(true, 3_050_000);
        assert!(!obs.watching());
        assert_eq!(obs.token(), None);
        obs.set_debug_down(false, 3_100_000);
        assert!(obs.watching());
        assert_eq!(obs.idle_at(3_100_000), None);
        assert_eq!(obs.tapped_idle_at(0.0, 3_600_000), Some(0.5));
        let tok5 = obs.token().expect("live after debug_down clears");
        assert_ne!(tok4, tok5);

        // Live tap health check catches a tap macOS disabled even before a
        // stalled tap thread processes `TapDisabledByTimeout`.
        assert_eq!(observer_token_with(&obs, || true), Some(tok5));
        assert_eq!(observer_token_with(&obs, || false), None);

        // Disable + recovery occurring during `tap_enabled()` changes the
        // epoch and must return None rather than a stale token.
        let tok_raced = observer_token_with(&obs, || {
            obs.disable();
            let prep = obs.begin_enable();
            assert!(obs.publish_enabled(prep, true, 4_000_000));
            true
        });
        assert_eq!(tok_raced, None);
    }

    #[test]
    fn observer_ignores_agent_screen_and_hold_replay_tags() {
        for tag in [
            TAG,
            super::super::key_hold::TAG,
            super::super::armed_hold::TAG,
        ] {
            let here = noted_here();
            observe_tap_event(CGEventType::KeyDown, tag);
            assert_eq!(
                noted_here(),
                here,
                "tag {tag:#x} must not count as fresh user input"
            );
        }
        let here = noted_here();
        observe_tap_event(CGEventType::KeyDown, 0);
        assert_eq!(noted_here(), here + 1, "untagged user event must count");
    }

    #[test]
    fn timestamped_user_buttons_ignore_older_out_of_order_events() {
        let state = UserButtonState::new();
        // Newer swallowed LeftDown (slot 0, ts = 200) runs before an older
        // passed LeftUp (slot 0, ts = 100) delivered asynchronously on the
        // ListenOnly thread: the older Up must NOT clear the held Left bit.
        state.on_delivered_at(0, true, 200);
        assert_eq!(state.snapshot().delivered, LEFT);
        state.on_delivered_at(0, false, 100);
        assert_eq!(state.snapshot().delivered, LEFT);

        // A newer LeftUp (ts = 300) clears it, and an older LeftDown (ts = 250)
        // cannot re-set it.
        state.on_delivered_at(0, false, 300);
        assert_eq!(state.snapshot().delivered, 0);
        state.on_delivered_at(0, true, 250);
        assert_eq!(state.snapshot().delivered, 0);

        // Middle (slot 2) and auxiliary button 4 (slot 3) track independently:
        // releasing button 4 cannot clear a held middle press, and button 4's
        // newer timestamp cannot discard a delayed middle transition.
        state.on_delivered_at(2, true, 400);
        state.on_delivered_at(3, true, 410);
        state.on_delivered_at(3, false, 420);
        assert_eq!(state.snapshot().delivered, OTHER);
        state.on_delivered_at(2, false, 405);
        assert_eq!(state.snapshot().delivered, 0);

        // Held/replayed/clear_held + CGEvent button-number extraction operate
        // on the exact auxiliary slot (button 4 held -> replayed -> delivered up
        // via observer or key_hold replay clears OTHER completely).
        state.on_held(1, true);
        assert_eq!(state.snapshot().held, RIGHT);
        state.clear_held();
        assert_eq!(state.snapshot().held, 0);
        let down_ev = CGEvent::new_mouse_event(
            None,
            CGEventType::OtherMouseDown,
            CGPoint::new(0.0, 0.0),
            CGMouseButton(4),
        )
        .expect("aux down CGEvent");
        CGEvent::set_integer_value_field(Some(&down_ev), CGEventField::MouseEventButtonNumber, 4);
        let up_ev = CGEvent::new_mouse_event(
            None,
            CGEventType::OtherMouseUp,
            CGPoint::new(0.0, 0.0),
            CGMouseButton(4),
        )
        .expect("aux up CGEvent");
        CGEvent::set_integer_value_field(Some(&up_ev), CGEventField::MouseEventButtonNumber, 4);
        let (down4, slot4) = event_button_slot(&down_ev).expect("aux down slot");
        let (up4, slot4_up) = event_button_slot(&up_ev).expect("aux up slot");
        assert_eq!((down4, up4, slot4, slot4_up), (true, false, 4, 4));
        state.on_held(slot4, down4);
        assert_eq!(state.snapshot().held, OTHER);
        state.on_replayed(slot4, down4);
        assert_eq!(state.snapshot().held, 0);
        assert_eq!(state.snapshot().delivered, OTHER);
        state.on_delivered_at(slot4_up, up4, 500);
        assert_eq!(state.snapshot().delivered, 0);
        assert_eq!(state.snapshot().held, 0);
    }

    #[test]
    fn a_loan_fences_only_its_own_process() {
        use super::super::app_turn::hold;
        let loan = hold(102_001, 1, What::Loan).unwrap();
        assert!(hold(102_002, 2, What::Keys).is_ok());
        drop(loan);
        assert!(hold(102_001, 2, What::Keys).is_ok());
    }
}
