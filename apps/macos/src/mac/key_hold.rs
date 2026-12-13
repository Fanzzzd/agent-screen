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
//!
//! For a while after an agent's input to an app in the background, the tap
//! also looks for that app coming to the front (`activation_hold`): from
//! then, the user's input for it, or for the app they had in front, is
//! held until `launch_front`'s give-back ends, then sent on.

mod activation;
mod tap;

use crate::model::WindowTarget;
use activation::start_on_activation;
pub(crate) use activation::{arm, give_back_ended};
use agent_screen_model::activation_hold;
use agent_screen_model::hold_takeover::{
    self, BACKSTOP, CARRIED_END_AFTER, Carried, Current, Replay, Start, yielding_destination,
};
use agent_screen_model::key_hold::{
    Destination, End, KeyHold, Kind, MAX_HOLD_MS, Seen, Verdict, destination, sent_on_discard,
};
use objc2_core_foundation::{CFMachPort, CFRetained};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tap::{install, install_annotated, kind_of};

/// Marks the keys this module sends on: "ASKH".
pub const TAG: i64 = 0x4153_4b48;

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

struct Held(CFRetained<CGEvent>);
// A CGEvent is a CF object, used from one thread at a time here.
unsafe impl Send for Held {}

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
        /// The app that came to the front after an agent's input to it,
        /// for a hold the tap started (`activation_hold`). Its events are
        /// told apart by WindowServer's front process, which macOS
        /// reports to the app late.
        came: Option<i32>,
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

/// The modifier flags a modifier tap sets: Shift, Control, Option,
/// Command and Fn. Caps Lock stays set after its key is up.
const MODIFIER_FLAGS: u64 = 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000 | 0x0080_0000;

/// What the last hold did, for `debugKeyHold`.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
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

pub fn last() -> Option<Stats> {
    *LAST.lock().unwrap_or_else(|e| e.into_inner())
}

struct Tap(CFRetained<CFMachPort>);
// A mach port is a kernel object; enabling a tap works from any thread.
unsafe impl Send for Tap {}
unsafe impl Sync for Tap {}
static TAP: OnceLock<Option<Tap>> = OnceLock::new();
/// A second tap, after WindowServer named each event's target process,
/// for the holds of `activation`: an app's coming to the front shows
/// there before `server_front` says so, and a key down the HID tap saw
/// bound for the user's app could still reach the app that came.
static ANNOTATED: OnceLock<Option<Tap>> = OnceLock::new();

/// What a hold holds (`Hold::status`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Still holding: `typed`, a key the user typed; `asked`, why the
    /// user's input asks it to end, for an owned hold.
    Holding { typed: bool, asked: Option<End> },
    /// It ended, at its own limit or by `finish`.
    Ended,
}

/// A hold in progress. Dropping it ends the hold and sends its keys on.
pub struct Hold {
    id: u64,
}

impl Hold {
    /// Whether it is still holding input, not yet ended by a press, a full
    /// hold or the time limit.
    pub fn holding(&self) -> bool {
        matches!(
            &*STATE.lock().unwrap_or_else(|e| e.into_inner()),
            State::Holding { id, .. } if *id == self.id
        )
    }

    /// What it holds, for an owner that ends it itself.
    pub fn status(&self) -> Status {
        match &*STATE.lock().unwrap_or_else(|e| e.into_inner()) {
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
    pub fn detach(self) -> u64 {
        let id = self.id;
        std::mem::forget(self);
        id
    }
}

/// Whether hold `id` still goes on: not ended, nor taken over.
pub(crate) fn holds(id: u64) -> bool {
    matches!(
        &*STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        State::Holding { id: current, .. } if *current == id
    )
}

/// Whether a hold that doesn't yield goes on, a front hold's or a
/// launch's, beside which a yielding one can't start.
pub(crate) fn other_holding() -> bool {
    matches!(
        &*STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        State::Holding {
            yielding: false,
            ..
        }
    )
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
        let _ = std::thread::Builder::new()
            .name("key-hold-end".into())
            .spawn(move || finish(id, End::Abandoned));
    }
}

/// Hold the input bound for `user`'s app, the user's front app, whose
/// window `user` has its key focus. None when the tap can't be installed,
/// or another hold is going on: input then goes as it would without one.
/// Input still draining from an ended hold is held by the new one, behind
/// what went out before it.
pub fn start(user: WindowTarget) -> Option<Hold> {
    start_with(user, None)
}

/// As `start`, holding the input bound for `also` too: Agent Screen, while
/// it stands in front of the user's app during a front hold. With `also`,
/// the caller ends the hold: a press or a full hold only asks, as the
/// keys before them can reach the user's window only once their app is in
/// front again. The time limit still ends it.
pub fn start_with(user: WindowTarget, also: Option<i32>) -> Option<Hold> {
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
    let tap = TAP.get_or_init(install).as_ref()?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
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
                    log::info!("key hold: hold {id} takes over yielding hold {old}");
                    hold = hold.take_over(old_hold);
                    carry = hold_takeover::carried(*old_asked, owned);
                } else {
                    // Keys held for another app would replay into this
                    // one: drop their key downs, as a guard's release does
                    // when the front moved.
                    log::info!(
                        "key hold: hold {id} for pid {app} ends yielding hold {old} for pid {} without its keys",
                        old_hold.app()
                    );
                    let held = old_hold.release(End::HandedBack);
                    let mark = replay_tag(*old);
                    send_on(
                        held,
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
            came: None,
        };
        if let Some(why) = end_now {
            // The user pressed during the hold taken over: end this one
            // as that press would have, once the guard could close the
            // agent's menu (`hold_takeover::CARRIED_END_AFTER`).
            if !end_after(id, CARRIED_END_AFTER, why) {
                log::warn!("key hold: couldn't end hold {id} at the press it took over");
            }
        }
    }
    CGEvent::tap_enable(&tap.0, true);
    log::debug!("key hold: holding keys for {app}");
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
        log::warn!("key hold: no timer for hold {id}");
    }
    spawned.is_ok()
}

/// End hold `id`, if it is still the one going on: make the user's window
/// key again, then send what it held on, or drop its key downs where they
/// would reach the agent's window. Keeps trying to make the window key
/// until `MAX_HOLD_MS` from the hold's start, blocking meanwhile. False
/// when the hold had ended already, or another call ended it first.
pub fn finish(id: u64, why: End) -> bool {
    let (user, app, came) = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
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
                settle_tap(&state);
                return true;
            }
            State::Holding {
                id: current,
                user,
                started,
                hold,
                came,
                ..
            } if *current == id => (user.map(|u| (u, *started)), hold.app(), *came),
            _ => return false,
        }
    };
    let focused_on_agent_display_of = |pid: i32| {
        super::ax::focused_window_id(pid).and_then(|w| {
            super::windows::find(w).map(|w| super::input::on_agent_display_at(w.bounds))
        })
    };
    let focused_on_agent_display = || focused_on_agent_display_of(app);
    // Input keeps being held meanwhile.
    let to = match (came, user) {
        // The give-back made the user's window key, or the app stays in
        // front: no window to make key here.
        (Some(came), _) => {
            let front = super::input::server_front();
            let shown = focused_on_agent_display_of(front);
            // The front may move on while accessibility answers.
            let to = if super::input::server_front() == front {
                activation_hold::destination(front, came, app, shown)
            } else {
                Destination::Discard
            };
            log::info!(
                "key hold: hold {id} for pid {came}'s coming to the front ends ({why:?}) with pid {front} in front; input {to:?}"
            );
            to
        }
        (None, Some((user, started))) => {
            let user_key = make_key(user, started + Duration::from_millis(MAX_HOLD_MS));
            let key_on_agent_display = match user_key {
                true => Some(false),
                false => focused_on_agent_display(),
            };
            let front_is_app = super::input::front() == Some(app);
            destination(front_is_app, user_key, key_on_agent_display)
        }
        // A yielding hold never moves the focus. The deadline must
        // also work while the guard is stuck in a window lookup.
        (None, None) => yielding_destination(
            why,
            super::menu_guard::menu_listed(),
            focused_on_agent_display,
            || super::input::front() == Some(app),
        ),
    };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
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
    // An app's coming to the front was held by the annotated tap: the
    // HID tap, on before the first replay, counts the replays and queues
    // fresh input behind them.
    if drain && let Some(Some(tap)) = TAP.get() {
        CGEvent::tap_enable(&tap.0, true);
    }
    send_on(held, why, started, to, mark);
    if drain {
        *state = State::Draining {
            until: Instant::now() + DRAIN,
            replay: Replay::new(mark, count),
        };
    }
    settle_tap(&state);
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
fn send_on(held: Vec<(Kind, Held)>, why: End, started: Instant, to: Destination, mark: i64) {
    let sent = to == Destination::Send;
    let key_downs = held.iter().filter(|(k, _)| *k == Kind::KeyDown).count();
    let stats = Stats {
        events: held.len(),
        key_downs,
        ms: started.elapsed().as_millis() as u64,
        end: why,
        sent,
        discarded: if sent { 0 } else { key_downs },
    };
    for (kind, Held(event)) in &held {
        if sent || sent_on_discard(*kind) {
            CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, mark);
            if matches!(kind, Kind::MouseDown | Kind::MouseUp) {
                super::real_input::user_buttons_event(event);
            }
            super::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
        }
    }
    match (why, sent) {
        (End::HandedBack, true) => log::info!("key hold: {stats:?}"),
        (_, true) => log::warn!("key hold: ended before the hand-back: {stats:?}"),
        (_, false) => log::warn!("key hold: no safe destination for held key downs: {stats:?}"),
    }
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(stats);
}

fn end_drain_later() {
    let _ = std::thread::Builder::new()
        .name("key-hold-drain".into())
        .spawn(|| {
            std::thread::sleep(DRAIN);
            end_drain();
        });
}

fn end_drain() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*state, State::Draining { until, .. } if Instant::now() >= until) {
        *state = State::Idle;
        settle_tap(&state);
    }
}

/// Turn the tap off unless a hold or a drain goes on, or an app is armed
/// (`activation_hold`): an idle tap still costs every event a trip
/// through it.
fn settle_tap(state: &State) {
    let came = matches!(state, State::Holding { came: Some(_), .. });
    let hid = !matches!(state, State::Idle) && !came;
    if !hid && let Some(Some(tap)) = TAP.get() {
        CGEvent::tap_enable(&tap.0, false);
    }
    let annotated = came || lock(&activation::WATCH).live(Instant::now());
    if !annotated && let Some(Some(tap)) = ANNOTATED.get() {
        CGEvent::tap_enable(&tap.0, false);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs on the tap's thread.
/// Turn a tap macOS turned off back on, if it still has a hold to mind:
/// the annotated tap an app's coming to the front, the HID one the rest.
fn reenable(annotated: bool) {
    let state = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let came = matches!(*state, State::Holding { came: Some(_), .. });
    let (on, tap) = if annotated {
        (
            came || lock(&activation::WATCH).live(Instant::now()),
            &ANNOTATED,
        )
    } else {
        (!matches!(*state, State::Idle) && !came, &TAP)
    };
    if on && let Some(Some(tap)) = tap.get() {
        CGEvent::tap_enable(&tap.0, true);
    }
}

/// A key up whose key down reached `app`, the user's app, follows it there
/// now, so no key stays down in it.
fn send_release(release: &CGEvent, id: u64, app: i32) {
    CGEvent::set_integer_value_field(
        Some(release),
        CGEventField::EventSourceUserData,
        replay_tag(id),
    );
    CGEvent::post_to_pid(app, Some(release));
}

/// Send the user's fresh event `cg` behind the held keys, which went out
/// before it, tagged as `replay`'s. False when it can't be copied: it then goes
/// as it is. The observer ignores the replay tag so delayed replays never
/// count as fresh input: this records the event first.
fn queue_behind(cg: &CGEvent, kind: CGEventType, replay: &mut Replay) -> bool {
    let Some(copy) = CGEvent::new_copy(Some(cg)) else {
        return false;
    };
    let button_number =
        CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber);
    let timestamp = CGEvent::timestamp(Some(cg));
    super::real_input::user_event_at(kind, button_number, timestamp);
    CGEvent::set_integer_value_field(
        Some(&copy),
        CGEventField::EventSourceUserData,
        replay.queued(),
    );
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&copy));
    true
}

/// Whether Agent Screen sent the event: a replay or a loan's, by its tag.
/// The annotated tap sees the agents' input posted to an app's process
/// too, which carries no tag: Agent Screen is its source.
fn is_ours(cg: &CGEvent, mark: i64, annotated: bool) -> bool {
    super::real_input::is_agent_screen_tag(mark)
        || (annotated
            && CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUnixProcessID)
                == i64::from(std::process::id()))
}

unsafe extern "C-unwind" fn seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    context: *mut std::ffi::c_void,
) -> *mut CGEvent {
    let annotated = !context.is_null();
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        reenable(annotated);
        return event.as_ptr();
    }
    let cg = unsafe { event.as_ref() };
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    let ours = is_ours(cg, mark, annotated);
    // Where WindowServer sends the event, read after it decided.
    let target = || {
        i32::try_from(CGEvent::integer_value_field(
            Some(cg),
            CGEventField::EventTargetUnixProcessID,
        ))
        .unwrap_or(0)
    };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if annotated && matches!(*state, State::Idle) && !ours {
        start_on_activation(&mut state, kind_of(kind, cg).0, target());
    }
    // Each tap minds its own holds: the annotated one an app's coming to
    // the front, the HID one the rest.
    let came = matches!(*state, State::Holding { came: Some(_), .. });
    if annotated != came {
        return event.as_ptr();
    }
    match &mut *state {
        State::Idle => event.as_ptr(),
        State::Draining { until, replay } => {
            if Instant::now() >= *until || !replay.defer(mark, ours) {
                return event.as_ptr();
            }
            if queue_behind(cg, kind, replay) {
                std::ptr::null_mut()
            } else {
                event.as_ptr()
            }
        }
        // The Stop chord while the mode acts: this tap would keep it from
        // the hot key, so it stops here, as in the armed hold.
        State::Holding { .. }
            if kind == CGEventType::KeyDown
                && !ours
                && super::hotkey::registered()
                && agent_screen_model::autonomy::stop_chord(
                    CGEvent::integer_value_field(Some(cg), CGEventField::KeyboardEventKeycode)
                        as u16,
                    CGEvent::flags(Some(cg)).0,
                ) =>
        {
            drop(state);
            log::info!("autonomy: the Stop chord, during a key hold");
            dispatch2::DispatchQueue::main()
                .exec_async(|| super::native::send(super::native::Native::StopChord));
            std::ptr::null_mut()
        }
        State::Holding {
            id,
            hold,
            ending,
            owned,
            asked,
            yielding,
            backstop,
            came,
            ..
        } => {
            let Some(copy) = CGEvent::new_copy(Some(cg)) else {
                return event.as_ptr();
            };
            let (kind, code) = kind_of(kind, cg);
            // macOS reports an app's coming to the front late: WindowServer
            // says where the event goes.
            let front = match came {
                Some(_) => target(),
                None => super::input::front().unwrap_or(0),
            };
            let seen = Seen {
                front,
                kind,
                code,
                ours,
            };
            let (verdict, back) = hold.see(seen, Held(copy));
            if verdict == Verdict::ToApp {
                if let Some(Held(release)) = back {
                    send_release(&release, *id, hold.app());
                }
                return std::ptr::null_mut();
            }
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
                Verdict::Pass | Verdict::ToApp => return event.as_ptr(),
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
            // An app's coming to the front has no owner to read `asked`.
            if *owned && came.is_none() {
                asked.get_or_insert(why);
            } else if !*ending {
                *ending = true;
                let id = *id;
                let _ = std::thread::Builder::new()
                    .name("key-hold-end".into())
                    .spawn(move || finish(id, why));
            }
            std::ptr::null_mut()
        }
    }
}
