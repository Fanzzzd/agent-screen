//! The user's input held while a new window of the agent's has their front
//! app's key focus (#110; the rules are in `agent_screen_model::key_hold`).
//! An active tap at the HID level, enabled only during a hold, takes the
//! key and mouse button events bound for that app and keeps them. When
//! the hold ends, at the latest after `MAX_HOLD_MS`, the user's window is
//! made key again and confirmed; only then does the input go out again, in
//! order, marked so the tap lets it through. Where that window can't be
//! made key by `MAX_HOLD_MS`, the input goes out only if the app's key
//! window is off the Agent Displays; otherwise its key downs are discarded
//! and the rest goes out, as mouse events go to the user's screen and key
//! ups keep the app's key state paired. The menu guard's yielding hold
//! makes no window key: its input goes on to the app's focused window as
//! it is, and ends `BACKSTOP` after the user's first input at the latest.

use crate::model::WindowTarget;
use crate::try_once::{InFlight, Report, TryOnce};
use agent_screen_model::hold_takeover::{
    self, BACKSTOP, CARRIED_END_AFTER, Carried, Current, Replay, Start, yielding_destination,
};
use agent_screen_model::key_hold::{
    Destination, End, KeyHold, Kind, MAX_HOLD_MS, Seen, Verdict, destination, sent_on_discard,
};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use parking_lot::Mutex;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Marks the keys this module sends on: "ASKH".
pub(crate) const TAG: i64 = 0x4153_4b48;

/// A batch's own marker keeps a previous hold's late events from ending
/// this drain. The prefix identifies replays to the other taps.
pub(crate) fn replay_tag(id: u64) -> i64 {
    (TAG << u32::BITS) | (id.cast_signed() & i64::from(u32::MAX))
}

pub(crate) fn is_replay(mark: i64) -> bool {
    mark == TAG || mark >> u32::BITS == TAG
}

/// Backstop if the tap misses an event, as when mouse drags coalesce.
const DRAIN: Duration = Duration::from_millis(300);

use super::clock::{Capture, Held};

enum State {
    Idle,
    Holding {
        id: u64,
        hold: KeyHold<Held>,
        started: Instant,
        /// The user's window, to make key again before anything goes out.
        /// None for a yielding hold, which never moves the focus.
        user: Option<WindowTarget>,
        /// A press or a full hold has asked for the end already.
        ending: bool,
        /// Its owner ends it (`start_with`): a press or a full hold only
        /// asks, in `asked`, and the owner calls `finish` once the user's
        /// app is in front again.
        owned: bool,
        asked: Option<End>,
        /// A new hold takes it over (`start_yielding`).
        yielding: bool,
        /// A yielding hold's `BACKSTOP` timer runs, from the user's first
        /// input.
        backstop: bool,
    },
    /// Queue fresh input only behind events still in flight.
    Draining {
        until: Instant,
        replay: Replay,
    },
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// How many key downs, presses and modifier taps of the user's any hold
/// has taken (`hold_takeover::is_user_input`). The menu guard compares two
/// readings: a hold that took its hold over takes the user's keys too.
static USER_INPUT: AtomicU64 = AtomicU64::new(0);

bitflags::bitflags! {
    /// The modifier flags a modifier tap sets: Shift, Control, Option, Command
    /// and Fn. Caps Lock stays set after its key is up.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ModifierFlags: u64 {
        const SHIFT = 0x0002_0000;
        const CONTROL = 0x0004_0000;
        const OPTION = 0x0008_0000;
        const COMMAND = 0x0010_0000;
        const FN = 0x0080_0000;
    }
}

/// What the last hold did, for `debugKeyHold`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stats {
    pub events: usize,
    pub key_downs: usize,
    pub ms: u64,
    pub end: End,
    /// Whether the held input went out or was dropped.
    pub sent: bool,
    /// Key downs dropped, when not sent.
    pub discarded: usize,
}

static LAST: Mutex<Option<Stats>> = Mutex::new(None);

pub(crate) fn last() -> Option<Stats> {
    *LAST.lock()
}

struct Tap(CFRetained<CFMachPort>);
// SAFETY: a mach port is a kernel object, and enabling or disabling a tap works from any thread.
unsafe impl Send for Tap {}
// SAFETY: see `Send`; the port is only enabled, disabled or queried through thread-safe CoreGraphics calls.
unsafe impl Sync for Tap {}
static TAP: TryOnce<Tap> = TryOnce::new();
static INSTALLING: InFlight<Tap> = InFlight::new();

/// What a hold holds (`Hold::status`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// Still holding: `typed`, a key the user typed; `asked`, why the
    /// user's input asks it to end, for an owned hold.
    Holding { typed: bool, asked: Option<End> },
    /// It ended, at its own limit or by `finish`.
    Ended,
}

/// A hold in progress. Dropping it ends the hold and sends its keys on.
pub(crate) struct Hold {
    id: u64,
}

impl Hold {
    /// Whether it is still holding input, not yet ended by a press, a full
    /// hold or the time limit.
    pub(crate) fn holding(&self) -> bool {
        matches!(
            &*STATE.lock(),
            State::Holding { id, .. } if *id == self.id
        )
    }

    /// What it holds, for an owner that ends it itself.
    pub(crate) fn status(&self) -> Status {
        match &*STATE.lock() {
            State::Holding {
                id, hold, asked, ..
            } if *id == self.id => Status::Holding {
                typed: hold.typed(),
                asked: *asked,
            },
            _ => Status::Ended,
        }
    }

    /// Its id, for a caller that ends it with `finish` itself.
    pub(crate) fn detach(self) -> u64 {
        let id = self.id;
        std::mem::forget(self);
        id
    }
}

/// Whether hold `id` still goes on: not ended, nor taken over.
pub(crate) fn holds(id: u64) -> bool {
    matches!(
        &*STATE
            .lock(),
        State::Holding { id: current, .. } if *current == id
    )
}

/// Whether a hold that doesn't yield goes on, a front hold's or a
/// launch's, beside which a yielding one can't start.
pub(crate) fn other_holding() -> bool {
    matches!(
        &*STATE.lock(),
        State::Holding {
            yielding: false,
            ..
        }
    )
}

/// Whether any hold goes on, whoever's it is.
pub(crate) fn any_holding() -> bool {
    matches!(&*STATE.lock(), State::Holding { .. })
}

/// How many key downs, presses and modifier taps of the user's the holds
/// have taken so far.
pub(crate) fn user_input_seen() -> u64 {
    USER_INPUT.load(Ordering::SeqCst)
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Making the user's window key waits on the app: not on the
        // caller's thread, which may be the main thread.
        let id = self.id;
        spawn_named("key-hold-end", move || {
            finish(id, End::Abandoned);
        });
    }
}

/// Hold the input bound for `user`'s app, the user's front app, whose
/// window `user` has its key focus. None when the tap can't be installed,
/// or another hold is going on: input then goes as it would without one.
/// Input still draining from an ended hold is held by the new one, behind
/// what went out before it.
pub(crate) fn start(user: WindowTarget) -> Option<Hold> {
    start_with(user, None)
}

/// As `start`, holding the input bound for `also` too: Agent Screen, while
/// it stands in front of the user's app during a front hold. With `also`,
/// the caller ends the hold: a press or a full hold only asks, as the
/// keys before them can reach the user's window only once their app is in
/// front again. The time limit still ends it.
pub(crate) fn start_with(user: WindowTarget, also: Option<i32>) -> Option<Hold> {
    begin(
        user.pid,
        Some(user),
        also,
        also.is_some(),
        Some(Duration::from_millis(MAX_HOLD_MS)),
    )
}

/// Hold the input bound for `app`, the user's front app, for an owner
/// that ends the hold itself with `finish`: a press or a full hold only
/// asks (`Hold::status`). A hold that doesn't yield, starting meanwhile,
/// takes it over with what it held, and it ends (`holds` turns false);
/// another yielding one doesn't start (`hold_takeover`). The guard of
/// agents' open menus holds the user's keys for as long as a menu takes
/// them (`menu_guard`), and must not keep a front hold or a launch's hold
/// from running. It never moves the focus, so it needs no window of the
/// user's (`hold_takeover::yielding_destination`). Holding costs nothing
/// until the user's first input; from then it ends `BACKSTOP` later at
/// the latest.
pub(crate) fn start_yielding(app: i32) -> Option<Hold> {
    begin(app, None, None, true, None)
}

/// A yielding hold is one with no window of the user's to make key.
fn begin(
    app: i32,
    user: Option<WindowTarget>,
    also: Option<i32>,
    owned: bool,
    limit: Option<Duration>,
) -> Option<Hold> {
    let yielding = user.is_none();
    let tap = TAP.get_or_try(install)?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    {
        let mut state = STATE.lock();
        let mut hold = match also {
            Some(other) => KeyHold::new(app).also(other),
            None => KeyHold::new(app),
        };
        let current = match &*state {
            State::Holding { yielding, .. } => Current::Holding {
                yielding: *yielding,
            },
            State::Idle | State::Draining { .. } => Current::Idle,
        };
        let mut carry = Carried::Nothing;
        match (hold_takeover::start(current, yielding), &mut *state) {
            (Start::Refuse, _) => return None,
            (
                Start::TakeOver,
                State::Holding {
                    id: old,
                    hold: old_hold,
                    asked: old_asked,
                    started: old_started,
                    ..
                },
            ) => {
                if hold_takeover::adopts(old_hold.app(), app) {
                    tracing::info!("key hold: hold {id} takes over yielding hold {old}");
                    hold = hold.take_over(old_hold);
                    carry = hold_takeover::carried(*old_asked, owned);
                } else {
                    // Keys held for another app would replay into this
                    // one: drop their key downs, as a guard's release does
                    // when the front moved.
                    tracing::info!(
                        "key hold: hold {id} for pid {app} ends yielding hold {old} for pid {} without its keys",
                        old_hold.app()
                    );
                    let held = old_hold.release(End::HandedBack);
                    let mark = replay_tag(*old);
                    send_on(
                        &held,
                        End::HandedBack,
                        *old_started,
                        Destination::Discard,
                        mark,
                    );
                }
            }
            _ => {}
        }
        let (asked, end_now) = match carry {
            Carried::Nothing => (None, None),
            Carried::Ask(why) => (Some(why), None),
            Carried::EndNow(why) => (None, Some(why)),
        };
        super::activation_hold::set_slot(super::activation_hold::Slot::KeyHold, true);
        *state = State::Holding {
            id,
            hold,
            started: Instant::now(),
            user,
            ending: end_now.is_some(),
            owned,
            asked,
            yielding,
            backstop: false,
        };
        if let Some(why) = end_now {
            // The user pressed during the hold taken over: end this one
            // as that press would have, once the guard could close the
            // agent's menu (`hold_takeover::CARRIED_END_AFTER`).
            if !end_after(id, CARRIED_END_AFTER, why) {
                tracing::warn!("key hold: couldn't end hold {id} at the press it took over");
            }
        }
    }
    CGEvent::tap_enable(&tap.0, true);
    tracing::debug!("key hold: holding keys for {app}");
    // However the launch goes, the hold ends in time.
    if let Some(limit) = limit {
        end_after(id, limit, End::TimedOut);
    }
    Some(Hold { id })
}

/// End hold `id` for `why` after `wait`, if it still goes on then.
/// False when the timer couldn't start.
fn end_after(id: u64, wait: Duration, why: End) -> bool {
    let spawned = std::thread::Builder::new()
        .name("key-hold-limit".into())
        .spawn(move || {
            std::thread::sleep(wait);
            finish(id, why);
        });
    if spawned.is_err() {
        tracing::warn!("key hold: no timer for hold {id}");
    }
    spawned.is_ok()
}

/// End hold `id`, if it is still the one going on: make the user's window
/// key again, then send what it held on, or drop its key downs where they
/// would reach the agent's window. Keeps trying to make the window key
/// until `MAX_HOLD_MS` from the hold's start, blocking meanwhile. False
/// when the hold had ended already, or another call ended it first.
pub(crate) fn finish(id: u64, why: End) -> bool {
    let (user, app) = {
        let mut state = STATE.lock();
        match &mut *state {
            // The menu guard's hold took nothing: there is no window to
            // make key, nor input to send, when the front moved on.
            State::Holding {
                id: current,
                yielding: true,
                hold,
                ..
            } if *current == id && hold.holds_nothing() => {
                hold.release(why);
                *state = State::Idle;
                super::activation_hold::set_slot(super::activation_hold::Slot::KeyHold, false);
                if let Some(tap) = TAP.get() {
                    CGEvent::tap_enable(&tap.0, false);
                }
                return true;
            }
            State::Holding {
                id: current,
                user,
                started,
                hold,
                ..
            } if *current == id => (user.map(|u| (u, *started)), hold.app()),
            _ => return false,
        }
    };
    let focused_on_agent_display = || {
        super::ax::focused_window_id(app).and_then(|w| {
            super::windows::find(w).map(|w| super::input::on_agent_display_at(w.bounds))
        })
    };
    // Input keeps being held meanwhile.
    let to = match user {
        Some((user, started)) => {
            let user_key = make_key(user, started + Duration::from_millis(MAX_HOLD_MS));
            let key_on_agent_display = if user_key {
                Some(false)
            } else {
                focused_on_agent_display()
            };
            let front_is_app = super::input::front() == Some(app);
            destination(front_is_app, user_key, key_on_agent_display)
        }
        // A yielding hold never moves the focus. The deadline must
        // also work while the guard is stuck in a window lookup.
        None => yielding_destination(
            why,
            super::menu_guard::menu_listed(),
            focused_on_agent_display,
            || super::input::front() == Some(app),
        ),
    };
    let mut state = STATE.lock();
    if !matches!(&*state, State::Holding { id: current, .. } if *current == id) {
        return false;
    }
    let State::Holding {
        mut hold, started, ..
    } = std::mem::replace(&mut *state, State::Idle)
    else {
        return false;
    };
    let held = hold.release(why);
    let why = hold.ended().unwrap_or(why);
    let drain = to == Destination::Send && !held.is_empty();
    let mark = replay_tag(id);
    let count = held.len();
    // The tap is waiting on the same lock. Start the drain deadline
    // after posting, so a slow post can't consume the entire interval.
    send_on(&held, why, started, to, mark);
    if drain {
        *state = State::Draining {
            until: Instant::now() + DRAIN,
            replay: Replay::new(mark, count),
        };
    }
    if !drain {
        super::activation_hold::set_slot(super::activation_hold::Slot::KeyHold, false);
    }
    if !drain && let Some(tap) = TAP.get() {
        CGEvent::tap_enable(&tap.0, false);
    }
    drop(state);
    if drain {
        end_drain_later();
    }
    true
}

/// Make `user` its app's key window, as a click on it would, and wait for
/// accessibility to say it is, asking again every 300 ms until `until`,
/// as a busy app can take a while. Asks at least once.
fn make_key(user: WindowTarget, until: Instant) -> bool {
    let key = || super::ax::focused_window_id(user.pid) == Some(user.window_id);
    loop {
        if key() {
            return true;
        }
        super::ax::make_main(user);
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_millis(300) {
            std::thread::sleep(Duration::from_millis(20));
            if key() {
                return true;
            }
        }
        if Instant::now() >= until {
            return false;
        }
    }
}

/// Send `held` on, in order, all of it or all but its key downs, and note
/// what the hold did. Called with the state locked, so input the tap sees
/// meanwhile waits and goes after.
fn send_on(held: &[(Kind, Held)], why: End, started: Instant, to: Destination, mark: i64) {
    let sent = to == Destination::Send;
    let key_downs = held.iter().filter(|(k, _)| *k == Kind::KeyDown).count();
    let stats = Stats {
        events: held.len(),
        key_downs,
        ms: crate::num::elapsed_ms(started),
        end: why,
        sent,
        discarded: if sent { 0 } else { key_downs },
    };
    for (kind, Held(event, stamp)) in held {
        if sent || sent_on_discard(*kind) {
            CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, mark);
            if matches!(kind, Kind::MouseDown | Kind::MouseUp) {
                super::real_input::user_buttons_event(event, *stamp);
            }
            super::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
        }
    }
    match (why, sent) {
        (End::HandedBack, true) => tracing::info!("key hold: {stats:?}"),
        (_, true) => tracing::warn!("key hold: ended before the hand-back: {stats:?}"),
        (_, false) => tracing::warn!("key hold: no safe destination for held key downs: {stats:?}"),
    }
    *LAST.lock() = Some(stats);
}

fn spawn_named(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(why) = std::thread::Builder::new().name(name.into()).spawn(work) {
        tracing::warn!("key hold: could not start {name}: {why}");
    }
}

fn end_drain_later() {
    spawn_named("key-hold-drain", || {
        std::thread::sleep(DRAIN);
        end_drain();
    });
}

fn end_drain() {
    let mut state = STATE.lock();
    if matches!(*state, State::Draining { until, .. } if Instant::now() >= until) {
        *state = State::Idle;
        super::activation_hold::set_slot(super::activation_hold::Slot::KeyHold, false);
        if let Some(tap) = TAP.get() {
            CGEvent::tap_enable(&tap.0, false);
        }
    }
}

/// The tap, on a thread of its own, disabled until a hold starts.
fn install() -> Option<Tap> {
    let mask = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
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
    let start = move |ready: Report<Tap>| {
        std::thread::Builder::new()
            .name("key-hold".into())
            .spawn(move || {
                // SAFETY: `seen` has the callback signature `CGEventTapCallBack` wants and only reads the event it is
                // handed. The user-info pointer is null because `seen` ignores it.
                let tap = unsafe {
                    CGEvent::tap_create(
                        CGEventTapLocation::HIDEventTap,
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
                // SAFETY: `kCFRunLoopDefaultMode` is a process-lifetime CoreFoundation constant, only read here.
                run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
                CGEvent::tap_enable(&tap, false);
                ready.made(Some(Tap(tap)));
                CFRunLoop::run();
            })
            .is_ok()
    };
    let tap = INSTALLING.get(Duration::from_secs(1), start);
    if tap.is_none() {
        tracing::warn!("key hold: no tap; keys typed during a launch go as they are");
    }
    tap
}

/// Runs on the tap's thread.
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
        let holding = !matches!(*STATE.lock(), State::Idle);
        if holding && let Some(tap) = TAP.get() {
            CGEvent::tap_enable(&tap.0, true);
        }
        return event.as_ptr();
    }
    // SAFETY: CoreGraphics hands the callback a non-null pointer to an event that stays alive and unaliased for the duration of the callback.
    let cg = unsafe { event.as_ref() };
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    let ours = super::real_input::is_agent_screen_tag(mark);
    let mut state = STATE.lock();
    match &mut *state {
        State::Idle => event.as_ptr(),
        State::Draining { until, replay } => {
            if Instant::now() >= *until || !replay.defer(mark, ours) {
                return event.as_ptr();
            }
            // Behind the held keys, which went out before it. The observer
            // ignores our replay tag so delayed replays never count as fresh
            // input; record this fresh user event now before re-tagging it.
            let Some(copy) = CGEvent::new_copy(Some(cg)) else {
                return event.as_ptr();
            };
            let button_number =
                CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber);
            let timestamp = Capture::read(cg).decoded.ok();
            super::real_input::user_event_at(kind, button_number, timestamp);
            CGEvent::set_integer_value_field(
                Some(&copy),
                CGEventField::EventSourceUserData,
                replay.queued(),
            );
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&copy));
            std::ptr::null_mut()
        }
        // The Stop chord while the mode acts: this tap would keep it from
        // the hot key, so it stops here, as in the armed hold.
        State::Holding { .. }
            if kind == CGEventType::KeyDown
                && !ours
                && super::hotkey::registered()
                && agent_screen_model::autonomy::stop_chord(
                    u16::try_from(CGEvent::integer_value_field(
                        Some(cg),
                        CGEventField::KeyboardEventKeycode,
                    ))
                    .unwrap_or(u16::MAX),
                    CGEvent::flags(Some(cg)).0,
                ) =>
        {
            drop(state);
            super::real_input::note_user_activity();
            tracing::info!("autonomy: the Stop chord, during a key hold");
            dispatch2::DispatchQueue::main()
                .exec_async(|| super::native::send(super::native::Native::StopChord));
            std::ptr::null_mut()
        }
        State::Holding { yielding: true, .. } if !ours && viewer_takes(kind) => event.as_ptr(),
        State::Holding {
            id,
            hold,
            ending,
            owned,
            asked,
            yielding,
            backstop,
            ..
        } => {
            let Some(copy) = CGEvent::new_copy(Some(cg)) else {
                return event.as_ptr();
            };
            let (kind, code) = kind_of(kind, cg);
            let seen = Seen {
                front: super::input::front().unwrap_or(0),
                kind,
                code,
                ours,
            };
            let verdict = hold.see(seen, Held::new(copy)).0;
            if verdict != Verdict::Pass && hold_takeover::is_user_input(kind) {
                USER_INPUT.fetch_add(1, Ordering::SeqCst);
                // Bound the user's keys without the menu guard's thread.
                if *yielding && !*backstop {
                    super::menu_guard::input_held();
                    // A timer that failed to start tries again at the
                    // next input.
                    *backstop = end_after(*id, BACKSTOP, End::TimedOut);
                }
            }
            let why = match verdict {
                Verdict::Pass => return event.as_ptr(),
                Verdict::Hold if kind != Kind::MouseDown => {
                    super::real_input::note_user_input();
                    return std::ptr::null_mut();
                }
                // A press means the user moved on: end the hold now, and
                // the press goes out after the keys before it.
                Verdict::Hold => {
                    super::real_input::note_user_input();
                    End::Pressed
                }
                Verdict::HoldAndEnd => {
                    super::real_input::note_user_input();
                    End::Full
                }
            };
            if *owned {
                asked.get_or_insert(why);
            } else if !*ending {
                *ending = true;
                let id = *id;
                spawn_named("key-hold-end", move || {
                    finish(id, why);
                });
            }
            std::ptr::null_mut()
        }
    }
}

/// Whether the user's mouse event goes to an agent's app through the Viewer,
/// not to the front app whose input a menu's hold keeps.
fn viewer_takes(kind: CGEventType) -> bool {
    !matches!(
        kind,
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged
    ) && super::viewer_input::portal::is_active()
}

/// What the hold sees of a tapped event: its kind, and its key code or
/// mouse button.
fn kind_of(kind: CGEventType, cg: &CGEvent) -> (Kind, i64) {
    let field = |f| CGEvent::integer_value_field(Some(cg), f);
    match kind {
        CGEventType::KeyDown => (Kind::KeyDown, field(CGEventField::KeyboardEventKeycode)),
        CGEventType::KeyUp => (Kind::KeyUp, field(CGEventField::KeyboardEventKeycode)),
        CGEventType::FlagsChanged
            if ModifierFlags::from_bits_truncate(CGEvent::flags(Some(cg)).0).is_empty() =>
        {
            (Kind::ModifiersUp, field(CGEventField::KeyboardEventKeycode))
        }
        CGEventType::FlagsChanged => (Kind::Modifiers, field(CGEventField::KeyboardEventKeycode)),
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            (Kind::MouseDown, field(CGEventField::MouseEventButtonNumber))
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            (Kind::MouseUp, field(CGEventField::MouseEventButtonNumber))
        }
        CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => (
            Kind::MouseDragged,
            field(CGEventField::MouseEventButtonNumber),
        ),
        _ => (Kind::Other, 0),
    }
}
