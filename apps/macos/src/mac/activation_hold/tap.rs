use super::{ACK_CV, PREFIX, Phase, Runtime, START, STATE, Watch, context, is_replay};
use crate::mac::{armed_hold, clock::Held, hotkey, key_hold, native, real_input};
use agent_screen_model::activation_hold::{Action, Edge, Key, Mouse, Shortcut, shortcut};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use parking_lot::Mutex;
use std::ptr::NonNull;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct Tap(CFRetained<CFMachPort>);

// SAFETY: a mach port is a kernel object, and enabling or disabling a tap works from any thread.
unsafe impl Send for Tap {}

// SAFETY: see `Send`; the port is only enabled, disabled or queried through thread-safe CoreGraphics calls.
unsafe impl Sync for Tap {}

static TAP: crate::try_once::TryOnce<Tap> = crate::try_once::TryOnce::new();

static INSTALLING: crate::try_once::InFlight<Tap> = crate::try_once::InFlight::new();

static STARTING: AtomicBool = AtomicBool::new(false);

/// The tap, on a thread of its own, disabled until a hold starts.
fn install() -> Option<Tap> {
    let mask = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::ScrollWheel,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
    ]
    .iter()
    .fold(0_u64, |mask, kind| mask | (1_u64 << kind.0));
    let start = move |ready: crate::try_once::Report<Tap>| {
        std::thread::Builder::new()
            .name("activation-hold".into())
            .spawn(move || {
                // SAFETY: `seen` has the callback signature `CGEventTapCallBack` wants and only reads the event it is
                // handed. The user-info pointer is null because `seen` ignores it.
                let tap = unsafe {
                    CGEvent::tap_create(
                        CGEventTapLocation::AnnotatedSessionEventTap,
                        CGEventTapPlacement::HeadInsertEventTap,
                        CGEventTapOptions::Default,
                        mask,
                        Some(seen),
                        std::ptr::null_mut(),
                    )
                };
                let Some(tap) = tap else {
                    ready.made(None);
                    return;
                };
                let (Some(source), Some(run_loop)) = (
                    CFMachPort::new_run_loop_source(None, Some(&tap), 0),
                    CFRunLoop::current(),
                ) else {
                    ready.made(None);
                    return;
                };
                // SAFETY: `kCFRunLoopCommonModes` is a process-lifetime CoreFoundation constant, only read here.
                run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
                {
                    let _control = CONTROL.lock();
                    STATE.lock().self_disable_pending += 1;
                    CGEvent::tap_enable(&tap, false);
                }
                ready.made(Some(Tap(tap)));
                CFRunLoop::run();
            })
            .is_ok()
    };

    INSTALLING.get(Duration::from_secs(1), start)
}

static CONTROL: Mutex<()> = Mutex::new(());

fn spawn(name: &str, run: fn()) -> bool {
    if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(run) {
        tracing::warn!(thread = name, %error, "activation hold worker failed to start");
        return false;
    }
    true
}

pub(crate) fn preinstall() {
    if TAP.get().is_some() || STARTING.swap(true, Ordering::AcqRel) {
        return;
    }
    if !spawn("activation-preinstall", || {
        LazyLock::force(&START);
        if TAP.get_or_try(install).is_some() {
            spawn("activation-watchdog", watchdog);
            spawn("activation-drain", super::replay::drain);
            spawn("activation-release", super::replay::release);
        }
        STARTING.store(false, Ordering::Release);
    }) {
        STARTING.store(false, Ordering::Release);
    }
}

pub(super) fn healthy() -> bool {
    TAP.get().is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0))
}

pub(super) fn ready() -> bool {
    if TAP.get().is_some() {
        return true;
    }
    if real_input::watching() {
        preinstall();
    }
    false
}

pub(crate) fn arm(watch: Watch) -> bool {
    let start = Instant::now();
    let Some(tap) = TAP.get() else {
        return false;
    };
    let _control = CONTROL.lock();
    let (enabled, failures) = {
        let s = STATE.lock();
        (s.enabled, s.model.stats.tap_broken)
    };
    if !enabled {
        CGEvent::tap_enable(&tap.0, true);
    }
    let healthy = CGEvent::tap_is_enabled(&tap.0);
    let mut s = STATE.lock();
    if s.model.stats.tap_broken != failures {
        return false;
    }
    if !healthy {
        tap_died(s, "arm");
        return false;
    }
    if !enabled {
        s.tap_epoch += 1;
    }
    s.enabled = true;
    let armed = s.model.arm(watch, context());
    if armed {
        s.last_arm_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    }
    ACK_CV.notify_all();
    armed
}

fn disable_if_idle(epoch: u64) {
    let _control = CONTROL.lock();
    let mut s = STATE.lock();
    if s.tap_epoch == epoch && s.enabled && s.model.phase() == Phase::Idle {
        s.enabled = false;
        s.self_disable_pending += 1;
        drop(s);
        if let Some(tap) = TAP.get() {
            CGEvent::tap_enable(&tap.0, false);
        }
    }
}

fn watchdog() {
    loop {
        let mut s = STATE.lock();
        let expired = s.model.expire(START.elapsed());
        if expired || !s.model.releases.is_empty() {
            ACK_CV.notify_all();
        }
        if s.enabled && s.model.phase() == Phase::Idle {
            let epoch = s.tap_epoch;
            drop(s);
            disable_if_idle(epoch);
            continue;
        }
        if let Some(at) = s.model.next_deadline() {
            ACK_CV.wait_until(&mut s, *START + at);
        } else {
            ACK_CV.wait(&mut s);
        }
    }
}

fn chord(cg: &CGEvent) -> Option<Shortcut> {
    let code = u16::try_from(CGEvent::integer_value_field(
        Some(cg),
        CGEventField::KeyboardEventKeycode,
    ))
    .ok()?;
    shortcut(code, CGEvent::flags(Some(cg)).0)
}

pub(crate) fn on_cancel_shortcut_hid(cg: &CGEvent) {
    if CGEvent::integer_value_field(Some(cg), CGEventField::KeyboardEventAutorepeat) != 0 {
        return;
    }
    let Some(chord) = chord(cg) else {
        return;
    };
    let registered = hotkey::registered();
    STATE
        .lock()
        .model
        .shortcut(chord, true, registered, START.elapsed());
    ACK_CV.notify_all();
}

fn modifier(code: u16, flags: u64) -> Option<Edge> {
    // Device-side masks distinguish a release while the other side is down.
    let (mask, side, pair) = match code {
        54 => (1 << 20, 0x10, 0x18),
        55 => (1 << 20, 8, 0x18),
        56 => (1 << 17, 2, 6),
        60 => (1 << 17, 4, 6),
        58 => (1 << 19, 0x20, 0x60),
        61 => (1 << 19, 0x40, 0x60),
        59 => (1 << 18, 1, 0x2001),
        62 => (1 << 18, 0x2000, 0x2001),
        57 => (1 << 16, 0, 0),
        63 => (1 << 23, 0, 0),
        _ => return None,
    };
    Some(
        if flags & mask != 0 && (flags & pair == 0 || flags & side != 0) {
            Edge::Down
        } else {
            Edge::Up
        },
    )
}

pub(super) fn tap_died(mut s: parking_lot::MutexGuard<'_, Runtime>, kind: &str) {
    let phase = s.model.phase();
    let enabled = s.enabled;
    s.self_disable_pending = 0;
    s.enabled = false;
    s.model.tap_died(START.elapsed());
    drop(s);
    ACK_CV.notify_all();
    tracing::debug!(kind, enabled, ?phase, "activation hold tap disabled");
}

fn disabled(runtime: &Mutex<Runtime>, kind: CGEventType, still_on: impl FnOnce() -> bool) {
    let mut s = runtime.lock();
    let user_input = kind == CGEventType::TapDisabledByUserInput;
    if !s.enabled {
        if user_input {
            s.self_disable_pending = s.self_disable_pending.saturating_sub(1);
        }
        return;
    }
    // WindowServer can deliver our own disable after the next enable.
    if user_input && s.self_disable_pending > 0 {
        let epoch = s.tap_epoch;
        drop(s);
        let on = still_on();
        s = runtime.lock();
        if !s.enabled || s.tap_epoch != epoch || (on && s.self_disable_pending > 0) {
            s.self_disable_pending = s.self_disable_pending.saturating_sub(1);
            return;
        }
    }
    tap_died(s, if user_input { "user input" } else { "timeout" });
}

unsafe extern "C-unwind" fn seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut CGEvent {
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        disabled(&STATE, kind, healthy);
        return event.as_ptr();
    }
    // SAFETY: the event remains live until this callback returns.
    let cg = unsafe { event.as_ref() };
    let action = handle(kind, cg);
    ACK_CV.notify_all();
    if action == Action::Stop {
        dispatch2::DispatchQueue::main().exec_async(|| native::send(native::Native::StopChord));
    }
    if action == Action::Pass {
        event.as_ptr()
    } else {
        std::ptr::null_mut()
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Source {
    Echo(u32),
    Bypass,
    Filter,
}

fn source(mark: i64, own: impl FnOnce() -> bool) -> Source {
    if is_replay(mark) {
        return Source::Echo(u32::try_from(mark ^ PREFIX).unwrap_or_default());
    }
    let upstream = key_hold::is_replay(mark) || mark == armed_hold::TAG;
    if mark == real_input::TAG || !upstream && own() {
        Source::Bypass
    } else {
        Source::Filter
    }
}

fn handle(kind: CGEventType, cg: &CGEvent) -> Action {
    use CGEventField as F;
    use CGEventType as T;
    let field = |f| CGEvent::integer_value_field(Some(cg), f);
    let mark = field(F::EventSourceUserData);
    let target = i32::try_from(field(F::EventTargetUnixProcessID)).unwrap_or_default();
    let code = u16::try_from(field(F::KeyboardEventKeycode)).unwrap_or(u16::MAX);
    let edge = match kind {
        T::KeyUp => Some(Edge::Up),
        T::KeyDown if field(F::KeyboardEventAutorepeat) != 0 => Some(Edge::Repeat),
        T::KeyDown => Some(Edge::Down),
        T::FlagsChanged => modifier(code, CGEvent::flags(Some(cg)).0),
        _ => None,
    };
    match source(mark, || {
        field(F::EventSourceUnixProcessID) == i64::from(crate::num::own_pid())
    }) {
        Source::Echo(seq) => {
            let mut s = STATE.lock();
            let ctx = context();
            let rejected = s.model.stats.rejected;
            let user = s.model.expected_user();
            let can_send = s.model.can_send(ctx);
            let action = s.model.echo(seq, target, edge.unwrap_or(Edge::Down), ctx);
            if rejected != s.model.stats.rejected {
                drop(s);
                tracing::debug!(target, ?user, can_send, "activation hold rejected replay");
            }
            return action;
        }
        Source::Bypass => return Action::Pass,
        Source::Filter => {}
    }
    if edge == Some(Edge::Down)
        && let Some(chord) = chord(cg)
    {
        let registered = hotkey::registered();
        let mut s = STATE.lock();
        if s.model.phase() == Phase::Idle {
            return Action::Pass;
        }
        return s.model.shortcut(chord, false, registered, START.elapsed());
    }
    if STATE.lock().model.phase() == Phase::Idle {
        return Action::Pass;
    }
    if let Some(edge) = edge {
        let Some(copy) = CGEvent::new_copy(Some(cg)) else {
            STATE.lock().model.abort("copy failed");
            return Action::Pass;
        };
        let key = Key {
            code,
            modifier: kind == T::FlagsChanged,
        };
        return STATE
            .lock()
            .model
            .key(key, edge, target, Held(copy, None), context());
    }
    let button = field(F::MouseEventButtonNumber);
    let mouse = match kind {
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown => {
            let window = [
                F::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
                F::MouseEventWindowUnderMousePointer,
            ]
            .into_iter()
            .find_map(|f| u32::try_from(field(f)).ok().filter(|&id| id != 0))
            .unwrap_or_default();
            Mouse::Down(button, window)
        }
        T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => Mouse::Drag(button),
        T::LeftMouseUp | T::RightMouseUp | T::OtherMouseUp => Mouse::Up(button),
        T::ScrollWheel => Mouse::Scroll,
        _ => return Action::Pass,
    };
    STATE.lock().model.mouse(mouse, target, context())
}

#[test]
fn replay_filter_precedes_source_pid_bypass() {
    assert_eq!(source(PREFIX | 7, || true), Source::Echo(7));
    for mark in [
        armed_hold::TAG,
        key_hold::TAG,
        key_hold::replay_tag(8),
        key_hold::replay_tag(u64::MAX),
    ] {
        assert_eq!(source(mark, || true), Source::Filter);
    }
    assert_eq!(source(real_input::TAG, || false), Source::Bypass);
    assert_eq!(source(0, || true), Source::Bypass);
    assert_eq!(source(0, || false), Source::Filter);
}

#[test]
fn opposite_modifier_can_stay_pressed_through_release() {
    assert_eq!(modifier(55, 0x0010_0018), Some(Edge::Down));
    assert_eq!(modifier(55, 0x0010_0010), Some(Edge::Up));
    assert_eq!(modifier(54, 0x0010_0010), Some(Edge::Down));
    assert_eq!(modifier(54, 0), Some(Edge::Up));
}

#[test]
fn intentional_disables_are_ignored_before_and_after_rearming() {
    let state = Mutex::new(Runtime {
        self_disable_pending: 2,
        ..Runtime::default()
    });
    disabled(&state, CGEventType::TapDisabledByUserInput, || false);
    assert_eq!(state.lock().self_disable_pending, 1);
    state.lock().enabled = true;
    disabled(&state, CGEventType::TapDisabledByUserInput, || {
        assert!(state.try_lock().is_some());
        true
    });
    let s = state.lock();
    assert_eq!(s.self_disable_pending, 0);
    assert_eq!(s.model.stats.tap_broken, 0);
    assert!(s.enabled);
}

#[test]
fn real_outages_win_over_pending_disables() {
    for kind in [
        CGEventType::TapDisabledByUserInput,
        CGEventType::TapDisabledByTimeout,
    ] {
        let state = Mutex::new(Runtime {
            enabled: true,
            self_disable_pending: 1,
            ..Runtime::default()
        });
        disabled(&state, kind, || kind == CGEventType::TapDisabledByTimeout);
        disabled(&state, kind, || false);
        let s = state.lock();
        assert_eq!(s.self_disable_pending, 0);
        assert_eq!(s.model.stats.tap_broken, 1);
        assert!(!s.enabled);
    }
}

#[test]
fn stale_disable_ignores_concurrent_shutdown_or_rearm_epoch() {
    // Concurrent disable_if_idle while STATE was dropped around still_on().
    let state = Mutex::new(Runtime {
        enabled: true,
        tap_epoch: 3,
        self_disable_pending: 1,
        ..Runtime::default()
    });
    disabled(&state, CGEventType::TapDisabledByUserInput, || {
        let mut s = state.lock();
        s.enabled = false;
        s.self_disable_pending += 1;
        false
    });
    {
        let s = state.lock();
        assert_eq!(s.model.stats.tap_broken, 0);
        assert_eq!(s.self_disable_pending, 1);
        assert!(!s.enabled);
    }

    // Concurrent disable_if_idle + arm() advancing tap_epoch while STATE was dropped.
    let state = Mutex::new(Runtime {
        enabled: true,
        tap_epoch: 3,
        self_disable_pending: 1,
        ..Runtime::default()
    });
    disabled(&state, CGEventType::TapDisabledByUserInput, || {
        let mut s = state.lock();
        s.self_disable_pending += 1;
        s.tap_epoch = 4;
        s.enabled = true;
        false
    });
    let s = state.lock();
    assert_eq!(s.model.stats.tap_broken, 0);
    assert_eq!(s.self_disable_pending, 1);
    assert!(s.enabled);
}
