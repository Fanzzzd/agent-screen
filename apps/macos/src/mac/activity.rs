//! The User Activity Monitor (ADR 0025): what the user is using, for Auto.
//! A thread samples the OS once a second, four times a second while a
//! crossing waits on it, and feeds `user_activity::Tracker`, which decides
//! which windows are In Use and whether the hands are At Rest. It runs only
//! while the mode is Auto; Ask and YOLO read one sample at decision time.
//!
//! Also here: the e2e instance's override of the sample (`debugActivity`),
//! and the lock, sleep and session observers that end a grant or a
//! Keyboard Borrow. They leave the Autonomy Mode alone.

use agent_screen_model::glow::place::ASLEEP;
use agent_screen_model::user_activity::{Hands, SAMPLE_MS, Sample, Tracker, WAITING_SAMPLE_MS};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The monitor's clock: ms since the app started.
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

pub(crate) fn now_ms() -> u64 {
    crate::num::elapsed_ms(*EPOCH)
}

fn user_idle_ms() -> u64 {
    crate::num::trunc_u64(super::ime::user_idle() * 1000.0)
}

struct State {
    tracker: Tracker,
    /// The sampler thread runs.
    running: bool,
    /// Bumped on each start and stop, so a thread from before a stop ends.
    generation: u64,
    /// The e2e override: fields set here replace the OS's.
    over: Option<serde_json::Map<String, Value>>,
    /// Bumped on each change of the override, so a sample read before it
    /// is not observed after.
    over_serial: u64,
    /// The last media read, and its windows.
    media: (Option<Instant>, Vec<u32>),
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        tracker: Tracker::default(),
        running: false,
        generation: 0,
        over: None,
        over_serial: 0,
        media: (None, Vec::new()),
    })
});

/// Crossings waiting on the monitor; while any does it samples every 250 ms.
static WAITING: AtomicU64 = AtomicU64::new(0);
/// The sampler sleeps on this, so a start or a waiting crossing wakes it.
static WAKE: LazyLock<(Mutex<()>, parking_lot::Condvar)> =
    LazyLock::new(|| (Mutex::new(()), parking_lot::Condvar::new()));
/// Set when the override changed, so decisions read it at once.
static DIRTY: AtomicBool = AtomicBool::new(false);

fn state() -> parking_lot::MutexGuard<'static, State> {
    STATE.lock()
}

/// Start the monitor: Auto was chosen, or the app launched in Auto. It
/// marks the active window and the window under the pointer as used now,
/// and takes the presses the catch still holds.
pub(crate) fn start() {
    let generation = {
        let mut s = state();
        if s.running {
            return;
        }
        s.running = true;
        s.generation += 1;
        s.generation
    };
    let spawned = std::thread::Builder::new()
        .name("agent-screen-activity".into())
        .spawn(move || {
            let (first, _) = sample();
            let presses = super::catch::recent_windows()
                .into_iter()
                .map(|(window, ago)| (window, first.now_ms.saturating_sub(ago)));
            state().tracker.seed(&first, presses);
            tracing::info!("autonomy: the activity monitor started");
            loop {
                let period = if WAITING.load(Ordering::Acquire) > 0 {
                    WAITING_SAMPLE_MS
                } else {
                    SAMPLE_MS
                };
                {
                    let (lock, wake) = &*WAKE;
                    let mut guard = lock.lock();
                    // Woken early or timed out: either way the loop samples.
                    wake.wait_for(&mut guard, Duration::from_millis(period));
                }
                if state().generation != generation {
                    break;
                }
                let (next, serial) = sample();
                let mut s = state();
                if s.generation != generation {
                    break;
                }
                if s.over_serial == serial {
                    s.tracker.observe(&next);
                }
            }
            tracing::info!("autonomy: the activity monitor stopped");
        });
    if let Err(error) = spawned {
        tracing::warn!("autonomy: the activity monitor did not start: {error}");
        state().running = false;
    }
}

/// Stop it: the mode left Auto. What it learned is kept for diagnostics.
pub(crate) fn stop() {
    let mut s = state();
    if s.running {
        s.running = false;
        s.generation += 1;
    }
    drop(s);
    WAKE.1.notify_all();
}

pub(crate) fn running() -> bool {
    state().running
}

/// A crossing waits on the monitor until the guard drops: it samples every
/// 250 ms meanwhile.
pub(crate) struct Waiting(());

impl Waiting {
    pub(crate) fn start() -> Self {
        WAITING.fetch_add(1, Ordering::AcqRel);
        WAKE.1.notify_all();
        Self(())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A press of the user's on `window`, from the global monitor.
pub(crate) fn pressed(window: u32) {
    let mut s = state();
    if s.running {
        s.tracker.pressed(window, now_ms());
    }
}

/// The user interrupted a grant or hold the mode opened.
pub(crate) fn interrupted() {
    state().tracker.interrupted(now_ms());
}

/// One completed untouched.
pub(crate) fn completed_untouched() {
    state().tracker.completed_untouched();
}

/// An armed hold ended.
pub(crate) fn hold_ended() {
    state().tracker.hold_ended(now_ms());
}

fn refresh_if_needed() {
    let fresh = !running() || DIRTY.swap(false, Ordering::AcqRel);
    if fresh {
        let (next, serial) = sample();
        let mut s = state();
        if s.over_serial != serial {
            // The override changed during the read: what it read is stale.
        } else if s.running {
            s.tracker.observe(&next);
        } else {
            // A one-off read: the facts are this sample's, and it marks
            // no window, but for the one a held button presses on, so
            // YOLO doesn't take a window the user is dragging.
            let pointer_window = next.pointer_window.filter(|_| next.button_down);
            s.tracker.observe(&Sample {
                active_window: None,
                pointer_window,
                ..next
            });
        }
    }
}

/// The hands now. While the monitor runs, its last sample with the
/// override on top, refreshed when the override just changed; otherwise
/// one fresh sample, as Ask and YOLO read at decision time. Screen lock
/// is always read live (honoring any `debugActivity` override) so Auto
/// never acts on a stale lock state (#414).
pub(crate) fn hands() -> Hands {
    refresh_if_needed();
    let mut h = state().tracker.hands(now_ms());
    h.locked = locked_now();
    h.unrestricted = crate::autonomy::unrestricted();
    h
}

/// Whether `window` is In Use. Only the running monitor knows; without it
/// no window is. The override's active and pointer windows count as used
/// now.
pub(crate) fn in_use(window: u32) -> bool {
    refresh_if_needed();
    let s = state();
    s.tracker.in_use(window, now_ms())
}

/// Whether the user holds a button with the pointer on `window`.
pub(crate) fn pressed_on(window: u32) -> bool {
    refresh_if_needed();
    state().tracker.pressed_on(window)
}

/// Since `window` was last used, as far as the monitor knows.
pub(crate) fn unused_ms(window: u32) -> Option<u64> {
    state().tracker.unused_ms(window, now_ms())
}

/// `debugActivity`: set fields of the sample, or clear the override with
/// `clear`. Decisions read it instead of the OS. It sends no input.
pub(crate) fn set_override(params: &serde_json::Map<String, Value>) {
    let mut s = state();
    let before = named(s.over.as_ref());
    s.over_serial += 1;
    if params.get("clear").and_then(Value::as_bool) == Some(true) {
        s.over = None;
    } else {
        let over = s.over.get_or_insert_with(Default::default);
        for key in [
            "idleMs",
            "activeWindow",
            "pointerWindow",
            "buttonDown",
            "keyDown",
            "composing",
            "secureInput",
            "locked",
            "awake",
            "onConsole",
            "systemPrompt",
            "mediaWindows",
        ] {
            if let Some(value) = params.get(key) {
                over.insert(key.into(), value.clone());
            }
        }
    }
    // A window the override named and no longer names was never the
    // user's: it is unused again at once.
    let after = named(s.over.as_ref());
    for window in before.difference(&after) {
        s.tracker.forget(*window);
    }
    drop(s);
    DIRTY.store(true, Ordering::Release);
    WAKE.1.notify_all();
}

/// The windows an override names as used.
fn named(over: Option<&serde_json::Map<String, Value>>) -> BTreeSet<u32> {
    let Some(over) = over else {
        return BTreeSet::new();
    };
    let one = |key: &str| over.get(key).and_then(Value::as_u64);
    let media = over
        .get("mediaWindows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64);
    [one("activeWindow"), one("pointerWindow")]
        .into_iter()
        .flatten()
        .chain(media)
        .filter_map(|n| u32::try_from(n).ok())
        .collect()
}

pub(crate) fn overridden() -> bool {
    state().over.is_some()
}

/// `debugAutonomy`'s `tracker`: each known window, and the hands.
pub(crate) fn debug_json() -> Value {
    let hands = hands();
    let now = now_ms();
    let s = state();
    let windows: Vec<Value> = s
        .tracker
        .known()
        .map(|(window, at)| {
            json!({
                "windowId": window,
                "unusedMs": now.saturating_sub(at),
                "inUse": s.tracker.in_use(window, now),
            })
        })
        .collect();
    json!({
        "running": s.running,
        "override": s.over.clone().map(Value::Object),
        "windows": windows,
        "hands": {
            "idleMs": hands.idle_ms,
            "atRest": hands.at_rest().is_ok(),
            "busy": hands.at_rest().err().map(|b| format!("{b:?}")),
            "yoloMayStart": hands.yolo_may_start().is_ok(),
            "interrupted": hands.interrupted,
            "unrestricted": hands.unrestricted,
        },
    })
}

/// Since the user's last input, read now rather than from the monitor's
/// last sample; the override's `idleMs` stands in for it.
pub(crate) fn idle_ms_now() -> u64 {
    let over = state()
        .over
        .as_ref()
        .and_then(|o| o.get("idleMs"))
        .and_then(Value::as_u64);
    over.unwrap_or_else(user_idle_ms)
}

/// Live screen-lock state read directly from the OS, honoring any
/// `debugActivity` override set in tests (#414).
pub(crate) fn locked_now() -> bool {
    let locked_override = state()
        .over
        .as_ref()
        .and_then(|o| o.get("locked"))
        .and_then(Value::as_bool);
    locked_override.unwrap_or_else(super::cg::screen_locked)
}

/// Live `(locked, system_prompt, secure_input)` read directly from the OS,
/// honoring any `debugActivity` override set in tests. A prompt parked out of
/// view counts: input on a User Display could still answer it.
pub(crate) fn live_guards() -> (bool, bool, bool) {
    let over = state().over.clone();
    let flag = |key: &str| {
        over.as_ref()
            .and_then(|o| o.get(key))
            .and_then(Value::as_bool)
    };
    let locked = flag("locked").unwrap_or_else(super::cg::screen_locked);
    let prompt = flag("systemPrompt").unwrap_or_else(|| !prompts().is_empty());
    let secure = flag("secureInput").unwrap_or_else(super::ime::secure_input);
    (locked, prompt, secure)
}

/// Why real input must not go now, read live: the screen is locked, all
/// the user's displays sleep, or another user's session is in front. None
/// when it may. Honors `debugActivity`'s `locked`, `awake` and `onConsole`
/// overrides in tests. Every borrowed key checks it, so input never lands
/// behind the lock screen or in another session.
pub(crate) fn session_pause() -> Option<&'static str> {
    pause_unless(|| (!super::cg::users_awake()).then_some(ASLEEP))
}

/// `session_pause` for a loan's next real event to `display`: the Red Glow
/// must still show on every screen it started on (`glow_place::lapse`),
/// which with the lid closed are the Agent Displays.
pub(crate) fn loan_pause(display: u32) -> Option<&'static str> {
    pause_unless(|| super::glow_place::lapse(display))
}

/// `session_pause` for putting a window back once a loan is over, with the
/// glow perhaps gone: some screen that could show it must be awake.
pub(crate) fn return_pause() -> Option<&'static str> {
    pause_unless(|| (!super::glow_place::awake()).then_some(ASLEEP))
}

/// `screens` says why the displays rule input out.
fn pause_unless(screens: impl FnOnce() -> Option<&'static str>) -> Option<&'static str> {
    let (locked, awake, console) = {
        let state = state();
        let flag = |key: &str| state.over.as_ref()?.get(key)?.as_bool();
        (flag("locked"), flag("awake"), flag("onConsole"))
    };
    let (locked_now, on_console) = super::cg::session_input_flags();
    if locked.unwrap_or(locked_now) {
        return Some("the Mac's screen is locked");
    }
    let screens = match awake {
        Some(false) => Some(ASLEEP),
        Some(true) => None,
        None => screens(),
    };
    if screens.is_some() {
        return screens;
    }
    if !console.unwrap_or(on_console) {
        return Some("another user's session is in front");
    }
    None
}

/// One look at the OS, with the override on top.
fn sample() -> (Sample, u64) {
    let (over, serial) = {
        let s = state();
        (s.over.clone(), s.over_serial)
    };
    let now = now_ms();
    let get = |key: &str| over.as_ref().and_then(|o| o.get(key)).cloned();
    let flag = |key: &str| get(key).and_then(|v| v.as_bool());
    let window = |key: &str| get(key).map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()));
    let idle_ms = get("idleMs")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(user_idle_ms);
    let locked = flag("locked").unwrap_or_else(super::cg::screen_locked);
    // An idle tick reads nothing else of the windows.
    let active = idle_ms < SAMPLE_MS + 200;
    let active_window = match window("activeWindow") {
        Some(w) => w,
        None if active && !locked => {
            super::app::frontmost_pid().and_then(super::ax::focused_window_id)
        }
        None => None,
    };
    let button_down = flag("buttonDown").unwrap_or_else(super::real_input::user_button_down);
    // A held button reads the window under it even while the pointer
    // rests: the user may hold a window they are dragging.
    let pointer_window = match window("pointerWindow") {
        Some(w) => w,
        None if (active || button_down) && !locked => window_under_pointer(),
        None => None,
    };
    let media_windows = match get("mediaWindows").and_then(|v| v.as_array().cloned()) {
        Some(list) => list
            .iter()
            .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect(),
        None => media_windows(),
    };
    let sample = Sample {
        now_ms: now,
        idle_ms,
        active_window,
        pointer_window,
        button_down,
        key_down: flag("keyDown").unwrap_or_else(modifier_held),
        composing: flag("composing").unwrap_or_else(composing),
        secure_input: flag("secureInput").unwrap_or_else(super::ime::secure_input),
        locked,
        system_prompt: flag("systemPrompt").unwrap_or_else(prompt_shows),
        media_windows,
    };
    (sample, serial)
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceFlagsState(state: i32) -> u64;
}

/// A modifier key is held.
pub(super) fn modifier_held() -> bool {
    use agent_screen_model::autonomy::{FLAG_COMMAND, FLAG_CONTROL, FLAG_OPTION, FLAG_SHIFT};
    // kCGEventSourceStateHIDSystemState.
    // SAFETY: `CGEventSourceFlagsState` takes a state ID by value and returns the current modifier flags; it has no pointer arguments.
    let flags = unsafe { CGEventSourceFlagsState(1) };
    flags & (FLAG_SHIFT | FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND) != 0
}

/// The window under the pointer, of another process, on a user screen.
fn window_under_pointer() -> Option<u32> {
    let event = objc2_core_graphics::CGEvent::new(None)?;
    let at = objc2_core_graphics::CGEvent::location(Some(&event));
    super::cg::on_screen_hit_candidates(24, 25)
        .into_iter()
        .find(|(_, layer, bounds)| *layer == 0 && bounds.contains((at.x, at.y)))
        .map(|(target, _, _)| target.window_id)
}

/// The frames of the macOS prompts on any screen, in view or not.
fn prompts() -> Vec<crate::model::Rect> {
    super::cg::on_screen_windows()
        .into_iter()
        .filter(|w| {
            (0..1000).contains(&w.layer)
                && agent_screen_model::alerts::is_prompt_owner(&w.owner_name)
        })
        .map(|w| w.bounds)
        .collect()
}

/// The bounds of the displays a window shows on: the user's and the agents'.
pub(super) fn displays_in_view() -> Vec<crate::model::Rect> {
    use crate::model::DisplayRole::{Agent, User};
    super::cg::active_displays()
        .into_iter()
        .filter(|&id| matches!(super::cg::window_display_role(id), User | Agent))
        .map(super::cg::display_bounds)
        .collect()
}

/// A macOS prompt shows on a display. A window manager parks the windows of
/// a workspace out of view past a screen's edge, a pixel of each still on
/// it, or in the closet: a prompt left there waits for nobody.
fn prompt_shows() -> bool {
    let prompts = prompts();
    if prompts.is_empty() {
        return false;
    }
    let displays = displays_in_view();
    prompts
        .iter()
        .any(|&frame| !agent_screen_model::regather::stranded(frame, &displays))
}

/// An input method composes: it is the current source and its process
/// shows a window on a user screen, its candidate window.
fn composing() -> bool {
    let Some(bundle) = super::ime::input_method_bundle() else {
        return false;
    };
    let pids: BTreeSet<i32> = super::app::pids_of_bundle_id(&bundle).into_iter().collect();
    if pids.is_empty() {
        return false;
    }
    super::cg::on_screen_where(|pid, _, bounds| pids.contains(&pid) && on_user_screen(&bounds))
        .iter()
        .any(|w| w.bounds.width > 1.0 && w.bounds.height > 1.0)
}

fn on_user_screen(bounds: &crate::model::Rect) -> bool {
    let mid = bounds.mid();
    super::cg::active_displays()
        .into_iter()
        .find(|&id| super::cg::display_bounds(id).contains(mid))
        .is_some_and(|id| super::cg::window_display_role(id) == crate::model::DisplayRole::User)
}

/// The on-screen windows on user screens of apps holding a display-sleep
/// assertion: video, a call. Read every 5 s.
fn media_windows() -> Vec<u32> {
    {
        let s = state();
        if let (Some(at), windows) = &s.media
            && at.elapsed() < Duration::from_secs(5)
        {
            return windows.clone();
        }
    }
    let pids = display_sleep_pids();
    let windows: Vec<u32> = if pids.is_empty() {
        Vec::new()
    } else {
        super::cg::on_screen_where(|pid, layer, bounds| {
            layer == 0 && pids.contains(&pid) && on_user_screen(&bounds)
        })
        .iter()
        .map(|w| w.target.window_id)
        .collect()
    };
    state().media = (Some(Instant::now()), windows.clone());
    windows
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMCopyAssertionsByProcess(out: *mut *const std::ffi::c_void) -> i32;
}

/// The pids holding `PreventUserIdleDisplaySleep`.
fn display_sleep_pids() -> BTreeSet<i32> {
    use objc2::rc::Retained;
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
    let mut raw: *const std::ffi::c_void = std::ptr::null();
    // SAFETY: `raw` is a valid out-pointer; on success IOKit stores a +1 CFDictionary there, and `raw` is only used when the call succeeded.
    if unsafe { IOPMCopyAssertionsByProcess(&raw mut raw) } != 0 || raw.is_null() {
        return BTreeSet::new();
    }
    // SAFETY: a +1 CFDictionary of pid (CFNumber) to an array of assertion dictionaries, toll-free bridged.
    let Some(dict) = (unsafe { Retained::from_raw(raw as *mut NSDictionary<NSNumber, NSArray>) })
    else {
        return BTreeSet::new();
    };
    let key = NSString::from_str("AssertType");
    let mut pids = BTreeSet::new();
    for pid in &dict.allKeys() {
        let Some(list) = dict.objectForKey(&pid) else {
            continue;
        };
        let holds = list.iter().any(|a| {
            a.downcast::<NSDictionary>()
                .ok()
                .and_then(|d| d.objectForKey(&key))
                .and_then(|t| t.downcast::<NSString>().ok())
                .is_some_and(|t| {
                    let t = t.to_string();
                    t == "PreventUserIdleDisplaySleep" || t == "NoDisplaySleepAssertion"
                })
        });
        if holds {
            pids.insert(pid.intValue());
        }
    }
    pids
}

/// Observe the screen locking, the Mac sleeping and the user session being
/// switched out: each sends `Native::SessionPaused`, which ends a grant and
/// a Keyboard Borrow. The Autonomy Mode stays as it is. Runs whatever the
/// mode, so a grant the user approved in Ask ends too.
pub(crate) fn watch_session() {
    use super::native::{Native, observe, send};
    use agent_screen_model::pointer_turn::Pause;
    use block2::RcBlock;
    use objc2_foundation::{NSNotification, NSOperationQueue, NSString};
    use std::ptr::NonNull;
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: these AppKit notification names are immutable framework constants.
    let changes = unsafe {
        [
            (
                objc2_app_kit::NSWorkspaceWillSleepNotification,
                Pause::Sleep,
                Some("the Mac is going to sleep"),
            ),
            (
                objc2_app_kit::NSWorkspaceDidWakeNotification,
                Pause::Sleep,
                None,
            ),
            (
                objc2_app_kit::NSWorkspaceSessionDidResignActiveNotification,
                Pause::SwitchedOut,
                Some("the session was switched out"),
            ),
            (
                objc2_app_kit::NSWorkspaceSessionDidBecomeActiveNotification,
                Pause::SwitchedOut,
                None,
            ),
        ]
    };
    for (name, reason, why) in changes {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            super::real_input::session_pause(reason, why.is_some());
            if let Some(why) = why {
                send(Native::SessionPaused(why));
            }
        });
        // SAFETY: `block` runs on the main thread and captures only values with static lifetime.
        unsafe {
            observe(
                &workspace,
                name,
                Some(&NSOperationQueue::mainQueue()),
                &block,
            );
        };
    }
    let distributed = objc2_foundation::NSDistributedNotificationCenter::defaultCenter();
    for (name, locked) in [
        ("com.apple.screenIsLocked", true),
        ("com.apple.screenIsUnlocked", false),
    ] {
        let name = NSString::from_str(name);
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            super::real_input::session_pause(Pause::Lock, locked);
            if locked {
                send(Native::SessionPaused("the screen locked"));
            }
        });
        // SAFETY: `block` runs on the main thread and captures only a bool.
        unsafe {
            observe(
                &distributed,
                &name,
                Some(&NSOperationQueue::mainQueue()),
                &block,
            );
        };
    }
}
