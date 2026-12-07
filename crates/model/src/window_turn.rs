//! Window Turn: Agent Sessions take turns at a window, with no card
//! (ADR 0030).
//!
//! The session that has a window says what it needs of it with `turn` on a
//! call it makes anyway: [`Turn::Use`] (the default), [`Turn::Free`] (not
//! using it now, others may take it between its steps; it comes back) or
//! [`Turn::Done`] (finished with it). Its calls on the window count as use
//! ([`Usage`]). [`avail`] turns the two into what a session that asks with
//! place_window may do: wait ([`Avail::Busy`], [`Avail::User`]), take it
//! for a visit that ends back with the holder ([`Avail::Visit`]), or take
//! it for good ([`Avail::Keep`]). [`Displays::turn_next`] picks where the
//! window goes next: to the first session waiting with a call in flight,
//! back to the session it was taken from, or nowhere.
//!
//! A reply about a window another session wants, has, or just took or
//! returned carries one entry in a `turns` array ([`Entry`]), fixed short
//! keys, every value from the reader's side:
//!
//! - `w`: the window id; `app`: its app's name.
//! - `st`: `use`, `free` or `done` on the reader's display, its state;
//!   `away` (the reader's, with `peer` for a visit, coming back by itself);
//!   `wait` (the reader asked, `peer` has it); `held` (`peer` has it, the
//!   reader has not asked); `gone` (it left the reader for good).
//! - `n`: sessions waiting for the reader's window, when above 0.
//! - `peer`: a Display Label, its task title cut at [`TITLE_MAX`]
//!   characters. For the reader's own window, the first waiter.
//! - `pst`: the holder's state, with `wait` and `held`: `use`, `idle`,
//!   `free`, `done`, `user` (the user took over its display).
//! - `s`: seconds away, waited, or the first waiter has waited.
//! - `from`: the session a window the reader took goes back to.
//! - `ev`, `why`: once, on the session's first reply after a change.
//!
//! No entry when no other session is involved. Object replies carry the
//! array as a `turns` key; a reply made of text carries it as one
//! `turns: [...]` line ([`line`]).

use crate::held::{Held, Place, Transfer};
use crate::model::{DisplayId, Displays, Disposition, Record, WindowId, WindowTarget};
use crate::session::Liveness;
use serde_json::Value;
use std::collections::BTreeMap;

/// A holder with no call on a window for this long has stopped using it.
pub const IDLE_MS: u64 = 30_000;

/// A waiter's place outlives its place_window call by this long; repeating
/// the call keeps it.
pub const PLACE_MS: u64 = 120_000;

/// The most characters of a task title in `peer`.
pub const TITLE_MAX: usize = 40;

/// The most characters of a structured `purpose` string (#412).
pub const PURPOSE_MAX: usize = 40;

/// Maximum `expect_seconds` that qualifies for immediate short-visit priority
/// between the holder's steps (#412).
pub const SHORT_VISIT_MAX_SECS: u64 = 30;

/// Maximum accepted `expect_seconds` or `in_seconds` promise (#412).
pub const MAX_NEGOTIATION_SECS: u64 = 3600;

/// After an earlier long waiter has waited this long, FIFO takes precedence
/// over newer short-visit jumps so long waiters never starve (#412).
pub const SHORT_VISIT_STARVATION_MS: u64 = 60_000;

/// Normalize a short structured `purpose` string: collapse whitespace, drop
/// empty input, and cap at [`PURPOSE_MAX`] Unicode characters (#412).
pub fn clean_purpose(raw: &str) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(PURPOSE_MAX).collect())
}

/// Clamp an optional duration in seconds into `1..=MAX_NEGOTIATION_SECS`.
pub fn clean_expect_secs(secs: u64) -> Option<u64> {
    (secs > 0).then(|| secs.min(MAX_NEGOTIATION_SECS))
}

/// A holder's yield promise carried alongside `turn: "free"` (#412).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Promise {
    /// Yield after roughly this many seconds (or earlier if idle).
    pub in_seconds: Option<u64>,
    /// Yield immediately once the current input step ends.
    pub at_step_end: bool,
}

/// Structured intent an asking session attaches to `place_window` (#412).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Intent {
    pub purpose: Option<String>,
    pub expect_secs: Option<u64>,
}

impl Intent {
    pub fn from_raw(purpose: Option<&str>, expect_secs: Option<u64>) -> Self {
        Self {
            purpose: purpose.and_then(clean_purpose),
            expect_secs: expect_secs.and_then(clean_expect_secs),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.purpose.is_none() && self.expect_secs.is_none()
    }
}

/// Compact representation of the first waiter's intent on the holder's `turns`
/// entry (`want: {peer, purpose?, s?}`) (#412).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Want {
    pub peer: String,
    pub purpose: Option<String>,
    pub s: Option<u64>,
}

/// What the holder says it needs of a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Turn {
    /// Using it: wait. Takeable after [`IDLE_MS`] without a call.
    #[default]
    Use,
    /// Not using it now: take it between the holder's input steps. It
    /// comes back.
    Free,
    /// Finished with it: take it for good.
    Done,
}

impl Turn {
    pub fn parse(text: &str) -> Option<Turn> {
        match text {
            "use" => Some(Turn::Use),
            "free" => Some(Turn::Free),
            "done" => Some(Turn::Done),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Turn::Use => "use",
            Turn::Free => "free",
            Turn::Done => "done",
        }
    }
}

/// What a call does to a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// Sends input: a click, keys, an element action.
    Input,
    /// Reads it: a screenshot, its element tree.
    Read,
    /// Waits for it to change (wait_for_change).
    Wait,
}

/// The holder's calls on a window: in flight, and when they last ran.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub inputs: u32,
    pub reads: u32,
    pub waits: u32,
    /// Since when a wait has run, while one does.
    pub wait_since_ms: Option<u64>,
    /// When the last input call ended.
    pub last_input_ms: Option<u64>,
    /// When a call on it last started or ended.
    pub last_touch_ms: Option<u64>,
}

impl Usage {
    pub fn start(&mut self, call: Call, now_ms: u64) {
        match call {
            Call::Input => self.inputs += 1,
            Call::Read => self.reads += 1,
            Call::Wait => {
                self.waits += 1;
                self.wait_since_ms.get_or_insert(now_ms);
            }
        }
        self.last_touch_ms = Some(now_ms);
    }

    pub fn end(&mut self, call: Call, now_ms: u64) {
        match call {
            Call::Input => {
                self.inputs = self.inputs.saturating_sub(1);
                self.last_input_ms = Some(now_ms);
            }
            Call::Read => self.reads = self.reads.saturating_sub(1),
            Call::Wait => {
                self.waits = self.waits.saturating_sub(1);
                if self.waits == 0 {
                    self.wait_since_ms = None;
                }
            }
        }
        self.last_touch_ms = Some(now_ms);
    }

    /// Both together: a window's own calls and its display's.
    pub fn merged(&self, other: &Usage) -> Usage {
        let later = |a: Option<u64>, b: Option<u64>| a.max(b);
        Usage {
            inputs: self.inputs + other.inputs,
            reads: self.reads + other.reads,
            waits: self.waits + other.waits,
            wait_since_ms: match (self.wait_since_ms, other.wait_since_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            last_input_ms: later(self.last_input_ms, other.last_input_ms),
            last_touch_ms: later(self.last_touch_ms, other.last_touch_ms),
        }
    }
}

/// The holder's display, as far as a turn goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Holder {
    /// The user took the display over.
    pub takeover: bool,
    /// Its connection closed moments ago: it may come back (Disconnect
    /// Grace).
    pub grace: bool,
}

/// What a session that asks for the window may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Avail {
    /// Wait: the holder is using it.
    Busy,
    /// Wait: the user took over the holder's display.
    User,
    /// Take it; it goes back to the holder after.
    Visit,
    /// Take it for good.
    Keep,
}

/// Rules 2 to 6, 19: what the holder's turn and calls leave to a taker.
/// `released`: a call carried `turn: "free"` after the last input.
pub fn avail(
    turn: Turn,
    u: &Usage,
    released: bool,
    holder: Holder,
    idle_ms: u64,
    now_ms: u64,
) -> Avail {
    avail_with_promise(turn, u, released, None, false, holder, idle_ms, now_ms)
}

/// Like [`avail`], honoring a holder's structured yield promise (`yield_at_ms`
/// or `at_step_end`) (#412).
#[allow(clippy::too_many_arguments)]
pub fn avail_with_promise(
    turn: Turn,
    u: &Usage,
    released: bool,
    yield_at_ms: Option<u64>,
    at_step_end: bool,
    holder: Holder,
    idle_ms: u64,
    now_ms: u64,
) -> Avail {
    let within = |at: Option<u64>| at.is_some_and(|t| now_ms.saturating_sub(t) < idle_ms);
    // No call that sends input is ever cut short, in any state.
    if u.inputs > 0 || holder.grace {
        return Avail::Busy;
    }
    if holder.takeover {
        return Avail::User;
    }
    if at_step_end || yield_at_ms.is_some_and(|at| now_ms >= at) {
        return match turn {
            Turn::Done => Avail::Keep,
            Turn::Use | Turn::Free => Avail::Visit,
        };
    }
    match turn {
        Turn::Done => Avail::Keep,
        Turn::Free => {
            if within(u.last_input_ms) && !released {
                Avail::Busy
            } else {
                Avail::Visit
            }
        }
        Turn::Use => {
            if u.reads > 0 || within(u.wait_since_ms) || within(u.last_touch_ms) {
                Avail::Busy
            } else {
                Avail::Visit
            }
        }
    }
}

/// The session a window goes back to after a visit.
#[derive(Clone, Debug, PartialEq)]
pub struct Away {
    pub from: DisplayId,
    pub since_ms: u64,
    /// Its turn when taken: a watcher's `free` comes back with it.
    pub turn: Turn,
    /// Its declared purpose when taken, restored on return (#412).
    pub purpose: Option<String>,
    /// Whether this visit jumped in as a short visit (`Why::ShortVisit`):
    /// when it finishes, the window returns to `from` ahead of any long waiter.
    pub short_visit: bool,
    /// Its record of the window when taken, which it gets back.
    pub record: Option<Record>,
}

/// A session in line for a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiter {
    pub display: DisplayId,
    pub since_ms: u64,
    /// Its place_window call is running: only then does the window move to
    /// it, so nothing arrives unasked.
    pub in_flight: bool,
    pub last_call_ms: u64,
    /// Monotonic token assigned on `join` so stale cleanup from an earlier
    /// transfer or wait call cannot mark a newer waiter inactive after Take Back.
    pub call_token: u64,
    /// Short structured purpose declared by the asker (<= 40 chars, #412).
    pub purpose: Option<String>,
    /// Expected duration in seconds declared by the asker (#412).
    pub expect_secs: Option<u64>,
}

impl Waiter {
    /// Whether this waiter qualifies for short-visit priority (`<= 30 s`, #412).
    pub fn is_short_visit(&self) -> bool {
        self.expect_secs
            .is_some_and(|s| s > 0 && s <= SHORT_VISIT_MAX_SECS)
    }
}

/// One window that has a turn, a visit or a line.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    /// Monotonic identity for this turn slot (changes if forgotten by Take Back
    /// and recreated later).
    pub slot_id: u64,
    /// The display that has it.
    pub holder: DisplayId,
    pub pid: i32,
    pub app: String,
    pub turn: Turn,
    /// A call carried `turn: "free"` after the holder's last input.
    pub released: bool,
    /// What the holder is doing with the window (<= 40 chars, #412).
    pub purpose: Option<String>,
    /// Monotonic timestamp when a `turn: "free"` + `in_seconds` promise matures (#412).
    pub yield_at_ms: Option<u64>,
    /// Holder promised to yield as soon as its current input step ends (#412).
    pub at_step_end: bool,
    pub away: Option<Away>,
    pub waiters: Vec<Waiter>,
    /// A move runs: one at a time per window.
    pub moving: bool,
    /// Destination display of the active move, when known (`turn_transfer`).
    pub moving_to: Option<DisplayId>,
    /// Whether the active move's destination waiter was a short visit when the
    /// transfer started, preserved even if `display_ended` removes the waiter
    /// before `turn_moved_if` commits (#414).
    moving_short_visit: bool,
    /// Monotonic token for the active move so stale transfer cleanup cannot
    /// clear a newer turn slot's `moving` flag after Take Back.
    move_token: Option<u64>,
    /// After a restart, the session key of the session it goes back to,
    /// until that session has a live display again.
    pub from_key: Option<String>,
}

impl Slot {
    fn new(slot_id: u64, holder: DisplayId, pid: i32, app: &str) -> Self {
        Slot {
            slot_id,
            holder,
            pid,
            app: app.to_string(),
            turn: Turn::Use,
            released: false,
            purpose: None,
            yield_at_ms: None,
            at_step_end: false,
            away: None,
            waiters: Vec::new(),
            moving: false,
            moving_to: None,
            moving_short_visit: false,
            move_token: None,
            from_key: None,
        }
    }

    fn is_plain(&self) -> bool {
        self.turn == Turn::Use
            && self.purpose.is_none()
            && self.yield_at_ms.is_none()
            && !self.at_step_end
            && self.away.is_none()
            && self.from_key.is_none()
            && self.waiters.is_empty()
            && !self.moving
    }

    /// Remaining seconds until the holder's yield promise matures, if any (#412).
    pub fn eta_secs(&self, now_ms: u64) -> Option<u64> {
        if self.at_step_end {
            Some(0)
        } else {
            self.yield_at_ms
                .map(|at| at.saturating_sub(now_ms).div_ceil(1000))
        }
    }
}

/// What just happened to a window, from the reader's side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    /// It arrived.
    Got,
    /// It left for a visit.
    Went,
    /// It came back.
    Back,
    /// It left for good.
    Left,
}

impl Ev {
    pub fn as_str(self) -> &'static str {
        match self {
            Ev::Got => "got",
            Ev::Went => "went",
            Ev::Back => "back",
            Ev::Left => "left",
        }
    }
}

/// Why it moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Its holder made no call on it for [`IDLE_MS`].
    Idle,
    /// Its holder marked it free (or its yield promise came due).
    Free,
    /// A short visit (`expect_seconds <= 30`) stepped in between the holder's steps (#412).
    ShortVisit,
    /// Its holder was done with it.
    Done,
    /// Its holder's display ended.
    End,
    /// The user's words named it.
    User,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::Idle => "idle",
            Why::Free => "free",
            Why::ShortVisit => "short_visit",
            Why::Done => "done",
            Why::End => "end",
            Why::User => "user",
        }
    }

    /// A visit: the window goes back after.
    fn visits(self) -> bool {
        matches!(self, Why::Idle | Why::Free | Why::ShortVisit)
    }
}

/// A change a session hears once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub to: DisplayId,
    pub w: WindowId,
    pub app: String,
    pub ev: Ev,
    pub why: Option<Why>,
    pub peer: Option<String>,
    pub s: Option<u64>,
}

/// Where a window goes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    /// To the first waiter with a call in flight.
    To(DisplayId, Why),
    /// Back to the session it was taken from.
    Back(DisplayId, Why),
}

/// Every window's turn, visit and line, and what each session has yet to
/// hear.
#[derive(Clone, Debug, Default)]
pub struct Turns {
    /// [`IDLE_MS`] unless a test shortened it; 0 reads as [`IDLE_MS`].
    pub idle_ms: u64,
    slots: BTreeMap<WindowId, Slot>,
    /// By display and window; window 0 for a display-wide call (rule 7).
    usage: BTreeMap<(DisplayId, WindowId), Usage>,
    events: Vec<Event>,
    next_move_token: u64,
    next_slot_id: u64,
    next_call_token: u64,
    /// Per-display monotonic counter bumped whenever a Window Turn involving
    /// that display starts or completes, so async pre-replay probes
    /// (`front_queue::look_kept`) invalidate only when a Window Turn crossed
    /// that display while probing (#412).
    move_epochs: BTreeMap<DisplayId, u64>,
}

/// One saved turn: the holder, the window, its state and the session key
/// of the session it goes back to, for the ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub holder: DisplayId,
    pub window: WindowId,
    pub pid: i32,
    /// The app's name, for the entries before the window is seen again.
    pub app: String,
    pub turn: Turn,
    pub from: Option<String>,
    /// Holder's declared purpose saved across restarts (#412).
    pub purpose: Option<String>,
}

impl Turns {
    pub fn idle(&self) -> u64 {
        if self.idle_ms == 0 {
            IDLE_MS
        } else {
            self.idle_ms
        }
    }

    pub fn slot(&self, window: WindowId) -> Option<&Slot> {
        self.slots.get(&window)
    }

    pub fn slots(&self) -> impl Iterator<Item = (&WindowId, &Slot)> {
        self.slots.iter()
    }

    /// Any window away or with a session in line: something may move.
    pub fn active(&self) -> bool {
        self.slots
            .values()
            .any(|s| s.away.is_some() || s.waiters.iter().any(|w| w.in_flight))
    }

    /// A call starts on `window` of display `display`, or on all of its
    /// windows. Input clears a released `free` and brings a `done` window
    /// back to `use` (rule 5).
    pub fn call_start(
        &mut self,
        display: DisplayId,
        window: Option<WindowId>,
        call: Call,
        now_ms: u64,
    ) {
        if call == Call::Input {
            let clear_windows: Vec<WindowId> = self
                .slots
                .iter()
                .filter(|&(&w, slot)| {
                    slot.holder == display
                        && window.is_none_or(|x| x == w)
                        && slot.waiters.is_empty()
                        && self.usage_of(display, w).inputs == 0
                        && (slot.at_step_end || slot.yield_at_ms.is_some_and(|at| now_ms >= at))
                })
                .map(|(&w, _)| w)
                .collect();
            for (w, slot) in self.slots.iter_mut() {
                if slot.holder == display && window.is_none_or(|x| x == *w) {
                    slot.released = false;
                    if slot.turn == Turn::Done {
                        slot.turn = Turn::Use;
                    }
                    // Only clear an already-matured promise when no input was
                    // already in flight and nobody is waiting, so an
                    // overlapping second input call never drops `at_step_end`
                    // before the first call completes.
                    if clear_windows.contains(w) {
                        slot.at_step_end = false;
                        slot.yield_at_ms = None;
                    }
                }
            }
        }
        self.usage
            .entry((display, window.unwrap_or(0)))
            .or_default()
            .start(call, now_ms);
    }

    pub fn call_end(
        &mut self,
        display: DisplayId,
        window: Option<WindowId>,
        call: Call,
        now_ms: u64,
    ) {
        self.usage
            .entry((display, window.unwrap_or(0)))
            .or_default()
            .end(call, now_ms);
    }

    /// A call named the window without reading or acting on it, as
    /// place_window or launch_app: it counts as use (rule 1).
    pub fn touch(&mut self, display: DisplayId, window: WindowId, now_ms: u64) {
        self.usage
            .entry((display, window))
            .or_default()
            .last_touch_ms = Some(now_ms);
    }

    /// The holder's calls on the window: its own and its display's.
    pub fn usage_of(&self, holder: DisplayId, window: WindowId) -> Usage {
        let own = self
            .usage
            .get(&(holder, window))
            .cloned()
            .unwrap_or_default();
        match self.usage.get(&(holder, 0)) {
            Some(all) => own.merged(all),
            None => own,
        }
    }

    /// Display `display` says `turn` for `window`, which it has. From a
    /// session the window is away from, `done` gives up its return
    /// (rule 12). False when the display has no say.
    pub fn set_turn(
        &mut self,
        display: DisplayId,
        window: WindowId,
        pid: i32,
        app: &str,
        turn: Turn,
    ) -> bool {
        self.set_turn_with(display, window, pid, app, turn, Promise::default(), None, 0)
    }

    /// Like [`Turns::set_turn`], recording an optional holder `purpose` and
    /// structured yield [`Promise`] (`in_seconds` / `at_step_end`) (#412).
    #[allow(clippy::too_many_arguments)]
    pub fn set_turn_with(
        &mut self,
        display: DisplayId,
        window: WindowId,
        pid: i32,
        app: &str,
        turn: Turn,
        promise: Promise,
        purpose: Option<&str>,
        now_ms: u64,
    ) -> bool {
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, display, pid, app)
        });
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
        if slot.holder == display {
            if let Some(clean) = purpose.and_then(clean_purpose) {
                slot.purpose = Some(clean);
            }
            match turn {
                Turn::Free if promise.in_seconds.is_some() && !promise.at_step_end => {
                    // `turn: "free"` with `in_seconds: N`: keep using until
                    // the promised deadline (unless already idle), then yield.
                    let secs = promise.in_seconds.unwrap_or(0).min(MAX_NEGOTIATION_SECS);
                    if secs == 0 {
                        slot.turn = Turn::Free;
                        slot.released = true;
                        slot.yield_at_ms = None;
                        slot.at_step_end = false;
                    } else {
                        slot.turn = Turn::Use;
                        slot.released = false;
                        slot.yield_at_ms = Some(now_ms.saturating_add(secs * 1000));
                        slot.at_step_end = false;
                    }
                }
                Turn::Free if promise.at_step_end => {
                    slot.turn = Turn::Free;
                    slot.released = true;
                    slot.at_step_end = true;
                    slot.yield_at_ms = promise
                        .in_seconds
                        .map(|s| now_ms.saturating_add(s.min(MAX_NEGOTIATION_SECS) * 1000));
                }
                Turn::Free => {
                    slot.turn = Turn::Free;
                    slot.released = true;
                    slot.yield_at_ms = None;
                    slot.at_step_end = false;
                }
                Turn::Use | Turn::Done => {
                    slot.turn = turn;
                    slot.released = false;
                    slot.yield_at_ms = None;
                    slot.at_step_end = false;
                }
            }
            true
        } else if slot.away.as_ref().is_some_and(|a| a.from == display) {
            if turn == Turn::Done {
                slot.away = None;
            }
            true
        } else {
            false
        }
    }

    /// Record or update the holder's declared `purpose` without changing its
    /// `turn` state (#412).
    pub fn set_purpose(
        &mut self,
        display: DisplayId,
        window: WindowId,
        pid: i32,
        app: &str,
        purpose: &str,
    ) -> bool {
        let Some(clean) = clean_purpose(purpose) else {
            return false;
        };
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, display, pid, app)
        });
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
        if slot.holder == display {
            slot.purpose = Some(clean);
            true
        } else {
            false
        }
    }

    /// Ensure a turn slot exists for `window` held by `holder` without touching
    /// `waiters` or rotating any in-flight waiter's `call_token` (used when
    /// `turn_transfer` starts a move for a waiter that already called `join`,
    /// or for a return move where `to` is not a waiter).
    pub fn ensure_slot(&mut self, window: WindowId, holder: DisplayId, pid: i32, app: &str) {
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, holder, pid, app)
        });
        if !slot.moving {
            slot.holder = holder;
        }
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
    }

    /// Display `waiter` asks for `window`, which `holder` has: a place in
    /// line, first come first served, one per session (rule 8). Returns a
    /// monotonic call token so only this wait/transfer's cleanup can clear
    /// its `in_flight` flag (`leave_call_token`).
    pub fn join(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        now_ms: u64,
    ) -> u64 {
        self.join_with_intent(window, holder, pid, app, waiter, Intent::default(), now_ms)
    }

    /// Like [`Turns::join`], storing the asking session's structured [`Intent`]
    /// (`purpose`, `expect_secs`) (#412).
    #[allow(clippy::too_many_arguments)]
    pub fn join_with_intent(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        intent: Intent,
        now_ms: u64,
    ) -> u64 {
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, holder, pid, app)
        });
        if !slot.moving {
            slot.holder = holder;
        }
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
        self.next_call_token += 1;
        let call_token = self.next_call_token;
        match slot.waiters.iter_mut().find(|w| w.display == waiter) {
            Some(w) => {
                w.in_flight = true;
                w.last_call_ms = now_ms;
                w.call_token = call_token;
                if intent.purpose.is_some() {
                    w.purpose = intent.purpose;
                }
                if intent.expect_secs.is_some() {
                    w.expect_secs = intent.expect_secs;
                }
            }
            None => slot.waiters.push(Waiter {
                display: waiter,
                since_ms: now_ms,
                in_flight: true,
                last_call_ms: now_ms,
                call_token,
                purpose: intent.purpose,
                expect_secs: intent.expect_secs,
            }),
        }
        call_token
    }

    /// The waiter's call returned: its place is kept for [`PLACE_MS`].
    pub fn leave_call(&mut self, window: WindowId, waiter: DisplayId, now_ms: u64) {
        if let Some(w) = self
            .slots
            .get_mut(&window)
            .and_then(|s| s.waiters.iter_mut().find(|w| w.display == waiter))
        {
            w.in_flight = false;
            w.last_call_ms = now_ms;
        }
    }

    /// Mark `waiter` inactive ONLY if its active `call_token` still matches
    /// `expected_token`, so stale cleanup after Take Back or a newer call
    /// never clears a newer waiter's `in_flight` flag.
    pub fn leave_call_token(
        &mut self,
        window: WindowId,
        waiter: DisplayId,
        expected_token: u64,
        now_ms: u64,
    ) -> bool {
        if let Some(w) = self.slots.get_mut(&window).and_then(|s| {
            s.waiters
                .iter_mut()
                .find(|w| w.display == waiter && w.call_token == expected_token)
        }) {
            w.in_flight = false;
            w.last_call_ms = now_ms;
            true
        } else {
            false
        }
    }

    pub fn waiter_token(&self, window: WindowId, waiter: DisplayId) -> Option<u64> {
        self.slots
            .get(&window)?
            .waiters
            .iter()
            .find(|w| w.display == waiter)
            .map(|w| w.call_token)
    }

    pub fn slot_id(&self, window: WindowId) -> Option<u64> {
        self.slots.get(&window).map(|s| s.slot_id)
    }

    /// Places whose call ended more than [`PLACE_MS`] ago leave the line;
    /// a slot with nothing left to say goes.
    pub fn prune(&mut self, now_ms: u64) {
        for slot in self.slots.values_mut() {
            slot.waiters
                .retain(|w| w.in_flight || now_ms.saturating_sub(w.last_call_ms) <= PLACE_MS);
        }
        let heard: Vec<WindowId> = self.events.iter().map(|e| e.w).collect();
        self.slots
            .retain(|w, slot| !slot.is_plain() || heard.contains(w));
    }

    /// A move of the window starts, or stopped without happening.
    pub fn set_moving(&mut self, window: WindowId, moving: bool) {
        if let Some(slot) = self.slots.get_mut(&window) {
            slot.moving = moving;
            if !moving {
                slot.moving_to = None;
                slot.moving_short_visit = false;
                slot.move_token = None;
            }
        }
    }

    /// Mark `window` as moving and return a unique token so only this transfer's
    /// cleanup can clear its `moving` flag.
    pub fn start_moving(&mut self, window: WindowId) -> Option<u64> {
        self.start_moving_inner(window, None)
    }

    /// Like [`Self::start_moving`], recording the destination display `to` so
    /// incoming transfers block overlapping input replay on `to` (#412).
    pub fn start_moving_to(&mut self, window: WindowId, to: DisplayId) -> Option<u64> {
        self.start_moving_inner(window, Some(to))
    }

    fn bump_move_epoch(&mut self, display: DisplayId) {
        let entry = self.move_epochs.entry(display).or_insert(0);
        *entry += 1;
    }

    fn start_moving_inner(&mut self, window: WindowId, to: Option<DisplayId>) -> Option<u64> {
        let holder = self.slots.get(&window)?.holder;
        self.next_move_token += 1;
        let token = self.next_move_token;
        {
            let slot = self.slots.get_mut(&window)?;
            slot.moving = true;
            slot.moving_to = to;
            slot.moving_short_visit = to.is_some_and(|dest| {
                slot.waiters
                    .iter()
                    .any(|w| w.display == dest && w.is_short_visit())
            });
            slot.move_token = Some(token);
        }
        self.bump_move_epoch(holder);
        if let Some(dest) = to {
            self.bump_move_epoch(dest);
        }
        Some(token)
    }

    /// Monotonic Window Turn movement epoch for `display` (bumped on every
    /// transfer start and completion involving `display`).
    pub fn move_epoch(&self, display: DisplayId) -> u64 {
        self.move_epochs.get(&display).copied().unwrap_or(0)
    }

    /// Whether any Window Turn is currently moving a window off OR onto `display`.
    pub fn moving_involving(&self, display: DisplayId) -> bool {
        self.slots
            .values()
            .any(|s| s.moving && (s.holder == display || s.moving_to == Some(display)))
    }

    /// Whether `window`'s current turn slot is still the exact in-flight move
    /// identified by `token`.
    pub fn is_moving_token(&self, window: WindowId, token: u64) -> bool {
        self.slots
            .get(&window)
            .is_some_and(|slot| slot.moving && slot.move_token == Some(token))
    }

    /// Clear `moving` on `window` ONLY if its slot still holds `token` (never
    /// clearing a newer turn created after Take Back).
    pub fn stop_moving(&mut self, window: WindowId, token: u64) {
        if let Some(slot) = self.slots.get_mut(&window)
            && slot.move_token == Some(token)
        {
            slot.moving = false;
            slot.moving_to = None;
            slot.moving_short_visit = false;
            slot.move_token = None;
        }
    }

    /// Display `id` ended (rules 13, 19): it leaves every line, a window
    /// away from it stays with its taker, and its calls count no more.
    pub fn display_ended(&mut self, id: DisplayId) {
        for slot in self.slots.values_mut() {
            slot.waiters.retain(|w| w.display != id);
            if slot.away.as_ref().is_some_and(|a| a.from == id) {
                slot.away = None;
            }
        }
        self.usage.retain(|(d, _), _| *d != id);
        self.events.retain(|e| e.to != id);
    }

    /// The window is gone from Agent Screen's hands: closed, or taken back
    /// by the user.
    pub fn forget(&mut self, window: WindowId) {
        self.slots.remove(&window);
        // News of it no session read yet would tell of a turn that ended.
        self.events.retain(|e| e.w != window);
    }

    /// Display `holder` lets `window` go: its turn there goes with it. A
    /// display the window is not with has no say.
    pub fn forget_held(&mut self, holder: DisplayId, window: WindowId) {
        if self.slot(window).is_some_and(|s| s.holder == holder) {
            self.forget(window);
        }
    }

    /// Display `id` is gone for good (rule 22): no slot outlives it. The
    /// windows it held have no turn left, and the display-ended rule runs
    /// for it, so a new display that reuses its id inherits nothing.
    pub fn display_removed(&mut self, id: DisplayId) {
        self.display_ended(id);
        // Leave an in-flight transfer's slot intact until `turn_moved_if` or
        // transfer rollback settles it (both validate `from_lifetime` so a
        // replacement display reusing `id` can never inherit ownership or a
        // return destination).
        let held: Vec<WindowId> = self
            .slots
            .iter()
            .filter(|(_, s)| s.holder == id && !s.moving)
            .map(|(&w, _)| w)
            .collect();
        for w in held {
            self.forget(w);
        }
    }

    /// Display `from` moved the window to `to`, another of its session's
    /// displays: `to` has it now.
    pub fn moved_within(&mut self, window: WindowId, from: DisplayId, to: DisplayId) {
        if let Some(slot) = self.slots.get_mut(&window).filter(|s| s.holder == from) {
            slot.holder = to;
        }
    }

    fn tell(&mut self, event: Event) {
        self.events
            .retain(|e| !(e.to == event.to && e.w == event.w));
        self.events.push(event);
    }
}

/// How the reader stands to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum St {
    Use,
    Free,
    Done,
    Away,
    Wait,
    Held,
    Gone,
}

impl St {
    pub fn as_str(self) -> &'static str {
        match self {
            St::Use => "use",
            St::Free => "free",
            St::Done => "done",
            St::Away => "away",
            St::Wait => "wait",
            St::Held => "held",
            St::Gone => "gone",
        }
    }

    fn of(turn: Turn) -> St {
        match turn {
            Turn::Use => St::Use,
            Turn::Free => St::Free,
            Turn::Done => St::Done,
        }
    }
}

/// What the holder is doing with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pst {
    Use,
    Idle,
    Free,
    Done,
    User,
}

impl Pst {
    pub fn as_str(self) -> &'static str {
        match self {
            Pst::Use => "use",
            Pst::Idle => "idle",
            Pst::Free => "free",
            Pst::Done => "done",
            Pst::User => "user",
        }
    }
}

/// One window, as the reader sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub w: WindowId,
    pub app: String,
    pub st: St,
    pub n: usize,
    pub peer: Option<String>,
    pub pst: Option<Pst>,
    pub s: Option<u64>,
    pub from: Option<String>,
    pub ev: Option<Ev>,
    pub why: Option<Why>,
    /// Holder's declared purpose (shown to waiting/checking sessions, #412).
    pub purpose: Option<String>,
    /// Holder's promised yield ETA in seconds (shown to waiting/checking sessions, #412).
    pub eta: Option<u64>,
    /// First waiter's declared intent (shown to the holder, #412).
    pub want: Option<Want>,
}

impl Entry {
    fn bare(w: WindowId, app: &str, st: St) -> Self {
        Entry {
            w,
            app: app.to_string(),
            st,
            n: 0,
            peer: None,
            pst: None,
            s: None,
            from: None,
            ev: None,
            why: None,
            purpose: None,
            eta: None,
            want: None,
        }
    }

    /// The entry as compact JSON, keys in their fixed order.
    pub fn json(&self) -> String {
        let text = |s: &str| Value::String(s.to_string()).to_string();
        let mut out = format!(
            r#"{{"w":{},"app":{},"st":"{}""#,
            self.w,
            text(&self.app),
            self.st.as_str()
        );
        if self.n > 0 {
            out.push_str(&format!(r#","n":{}"#, self.n));
        }
        if let Some(peer) = &self.peer {
            out.push_str(&format!(r#","peer":{}"#, text(peer)));
        }
        if let Some(pst) = self.pst {
            out.push_str(&format!(r#","pst":"{}""#, pst.as_str()));
        }
        if let Some(s) = self.s {
            out.push_str(&format!(r#","s":{s}"#));
        }
        if let Some(purpose) = &self.purpose {
            out.push_str(&format!(r#","purpose":{}"#, text(purpose)));
        }
        if let Some(eta) = self.eta {
            out.push_str(&format!(r#","eta":{eta}"#));
        }
        if let Some(want) = &self.want {
            out.push_str(&format!(r#","want":{{"peer":{}"#, text(&want.peer)));
            if let Some(purpose) = &want.purpose {
                out.push_str(&format!(r#","purpose":{}"#, text(purpose)));
            }
            if let Some(s) = want.s {
                out.push_str(&format!(r#","s":{s}"#));
            }
            out.push('}');
        }
        if let Some(from) = &self.from {
            out.push_str(&format!(r#","from":{}"#, text(from)));
        }
        if let Some(ev) = self.ev {
            out.push_str(&format!(r#","ev":"{}""#, ev.as_str()));
        }
        if let Some(why) = self.why {
            out.push_str(&format!(r#","why":"{}""#, why.as_str()));
        }
        out.push('}');
        out
    }

    /// The fixed note that goes with `ev`, if any.
    pub fn note(&self) -> Option<String> {
        match (self.ev?, &self.from) {
            (Ev::Got, Some(from)) => Some(format!(
                "It changed while away: look before you act. Pass turn: done when you finish; it goes back to {from}."
            )),
            (Ev::Got | Ev::Back, _) => {
                Some("It changed while away: look before you act.".to_string())
            }
            _ => None,
        }
    }
}

/// The `turns` array, for an object reply's `turns` key.
pub fn value(entries: &[Entry]) -> Value {
    serde_json::from_str(&array(entries)).unwrap_or(Value::Null)
}

/// The `turns` line for a reply made of text, or an error's text.
pub fn line(entries: &[Entry]) -> String {
    format!("turns: {}", array(entries))
}

fn array(entries: &[Entry]) -> String {
    let items: Vec<String> = entries.iter().map(Entry::json).collect();
    format!("[{}]", items.join(","))
}

/// The notes of entries that carry `ev`, joined.
pub fn notes(entries: &[Entry]) -> Option<String> {
    let notes: Vec<String> = entries.iter().filter_map(Entry::note).collect();
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// A Display Label for `peer`: "Claude Code · Book flights", the title cut
/// at [`TITLE_MAX`] characters.
pub fn peer(client: &str, title: &str) -> String {
    let title: String = title.chars().take(TITLE_MAX).collect();
    format!("{client} · {}", title.trim_end())
}

/// The holder's state and its seconds in it, from its session's liveness
/// and whether the user has taken over its display: for a `held` entry,
/// which launch_app gives before anyone asks.
pub fn holder_state(liveness: &Liveness, takeover: bool) -> (Pst, u64) {
    let (busy, secs) = match *liveness {
        Liveness::InFlight { busy_secs } => (true, busy_secs),
        // Its Disconnect Grace: it may come back in a moment.
        Liveness::Disconnected { disconnected_secs } => (true, disconnected_secs),
        Liveness::Idle { idle_secs } => (idle_secs * 1000 < IDLE_MS, idle_secs),
    };
    let pst = if takeover {
        Pst::User
    } else if busy {
        Pst::Use
    } else {
        Pst::Idle
    };
    (pst, secs)
}

impl<H> Displays<H> {
    /// Display `id`'s label for `peer` and `from`.
    fn peer_of(&self, id: DisplayId) -> Option<String> {
        let d = self.get(id)?;
        Some(match &d.owner {
            Some(o) => peer(&o.client, &o.title),
            None => d.label(),
        })
    }

    /// The holder's display as a turn sees it.
    pub fn turn_holder(&self, id: DisplayId) -> Holder {
        let d = self.get(id);
        Holder {
            takeover: d.is_some_and(|d| d.takeover),
            grace: d.is_some_and(|d| d.disconnected_at_ms.is_some()),
        }
    }

    /// What a session asking for `window` may do now. None when it has no
    /// turn or line.
    pub fn turn_avail(&self, window: WindowId, now_ms: u64) -> Option<Avail> {
        let slot = self.turns.slot(window)?;
        Some(avail_with_promise(
            slot.turn,
            &self.turns.usage_of(slot.holder, window),
            slot.released,
            slot.yield_at_ms,
            slot.at_step_end,
            self.turn_holder(slot.holder),
            self.turns.idle(),
            now_ms,
        ))
    }

    /// Pick the next live in-flight waiter, honoring short-visit priority
    /// (`expect_seconds <= 30`) unless the earliest waiter has already waited
    /// past [`SHORT_VISIT_STARVATION_MS`] (#412).
    fn pick_waiter(&self, slot: &Slot, now_ms: u64) -> Option<DisplayId> {
        let live = |id: DisplayId| self.get(id).is_some_and(|d| d.is_live());
        let eligible: Vec<&Waiter> = slot
            .waiters
            .iter()
            .filter(|w| w.in_flight && w.display != slot.holder && live(w.display))
            .collect();
        Self::select_waiter(&eligible, now_ms).map(|w| w.display)
    }

    fn select_waiter<'a>(eligible: &[&'a Waiter], now_ms: u64) -> Option<&'a Waiter> {
        let first = *eligible.first()?;
        let starved = now_ms.saturating_sub(first.since_ms) >= SHORT_VISIT_STARVATION_MS;
        if !starved && let Some(&short) = eligible.iter().find(|w| w.is_short_visit()) {
            return Some(short);
        }
        Some(first)
    }

    /// The live waiter next in line for `slot`, honoring short-visit priority
    /// and the 60 s starvation floor (for Peek and Viewer UI, #412). Prefers
    /// in-flight waiters (matching [`Self::pick_waiter`]) and falls back to
    /// queued live waiters when none is currently in flight.
    pub fn next_waiter<'a>(&self, slot: &'a Slot, now_ms: u64) -> Option<&'a Waiter> {
        let live = |id: DisplayId| self.get(id).is_some_and(|d| d.is_live());
        let in_flight: Vec<&'a Waiter> = slot
            .waiters
            .iter()
            .filter(|w| w.in_flight && w.display != slot.holder && live(w.display))
            .collect();
        if let Some(chosen) = Self::select_waiter(&in_flight, now_ms) {
            return Some(chosen);
        }
        let queued: Vec<&'a Waiter> = slot
            .waiters
            .iter()
            .filter(|w| w.display != slot.holder && live(w.display))
            .collect();
        Self::select_waiter(&queued, now_ms)
    }

    /// The first live waiter with a call in flight, and the live session
    /// the window goes back to.
    fn turn_parties(&self, slot: &Slot, now_ms: u64) -> (Option<DisplayId>, Option<DisplayId>) {
        let live = |id: DisplayId| self.get(id).is_some_and(|d| d.is_live());
        let first = self.pick_waiter(slot, now_ms);
        let from = slot.away.as_ref().map(|a| a.from).filter(|&f| live(f));
        (first, from)
    }

    /// Rules 10, 14, 15 for a holder whose display ended, or is about to:
    /// a window it took on a visit goes back, and one a session waits for
    /// goes on, unless the holder keeps it for the user's review.
    fn turn_on_end(&self, window: WindowId, slot: &Slot, now_ms: u64) -> Next {
        let (first, from) = self.turn_parties(slot, now_ms);
        let kept = self
            .get(slot.holder)
            .and_then(|d| d.records.get(&window))
            .is_some_and(|r| r.disposition == Some(Disposition::Keep));
        let returning_short_visit = slot.away.as_ref().is_some_and(|a| a.short_visit);
        match (first, from) {
            (_, Some(from)) if returning_short_visit => Next::Back(from, Why::End),
            (Some(to), _) if from.is_some() || !kept => Next::To(to, Why::End),
            (_, Some(from)) => Next::Back(from, Why::End),
            _ => Next::Stay,
        }
    }

    /// Rules 10, 13, 14 + #412 short visits: where `window` goes next.
    pub fn turn_next(&self, window: WindowId, now_ms: u64) -> Next {
        let Some(slot) = self.turns.slot(window) else {
            return Next::Stay;
        };
        if slot.moving {
            return Next::Stay;
        }
        if !self.get(slot.holder).is_some_and(|d| d.is_live()) {
            return self.turn_on_end(window, slot, now_ms);
        }
        let (first, from) = self.turn_parties(slot, now_ms);
        let why = match self.turn_avail(window, now_ms) {
            Some(Avail::Visit)
                if slot.turn == Turn::Free
                    || slot.at_step_end
                    || slot.yield_at_ms.is_some_and(|at| now_ms >= at) =>
            {
                Why::Free
            }
            Some(Avail::Visit) => Why::Idle,
            Some(Avail::Keep) => Why::Done,
            _ => {
                // Short visit (`expect_seconds <= 30`) jumps in between the
                // holder's steps without waiting for the 30 s idle timeout, as
                // long as no call is in flight, the holder is not in Takeover
                // or Disconnect Grace, no future yield promise locks the window,
                // the window is not already away on a visit, and `pick_waiter`
                // selects a short visitor (honoring the 60 s anti-starvation
                // floor for earlier long waiters) (#412).
                let holder = self.turn_holder(slot.holder);
                let usage = self.turns.usage_of(slot.holder, window);
                let between_steps = usage.inputs == 0 && usage.reads == 0 && usage.waits == 0;
                let locked_by_promise = slot.yield_at_ms.is_some_and(|at| now_ms < at);
                if slot.away.is_none()
                    && !holder.takeover
                    && !holder.grace
                    && between_steps
                    && !locked_by_promise
                    && let Some(short_id) = first
                    && slot
                        .waiters
                        .iter()
                        .any(|w| w.display == short_id && w.is_short_visit())
                {
                    return Next::To(short_id, Why::ShortVisit);
                }
                return Next::Stay;
            }
        };
        let returning_short_visit = slot.away.as_ref().is_some_and(|a| a.short_visit);
        match (first, from) {
            (_, Some(from)) if returning_short_visit => Next::Back(from, why),
            (Some(to), _) => Next::To(to, why),
            (None, Some(from)) => Next::Back(from, why),
            (None, None) => Next::Stay,
        }
    }

    /// Rule 15: the windows display `id` has that go on by turn, not home
    /// or closed, when it ends: to the session it took them from, or to a
    /// session waiting. Dismissing it leaves them out, and so do the
    /// Handovers its end sends home. A window already moving off it
    /// counts too, so dismissing never sends it home mid-move.
    pub fn turn_leaving(&self, id: DisplayId) -> Vec<WindowId> {
        self.turns
            .slots()
            .filter(|&(&w, s)| self.leaves_by_turn(id, w, s))
            .map(|(&w, _)| w)
            .collect()
    }

    fn leaves_by_turn(&self, id: DisplayId, w: WindowId, s: &Slot) -> bool {
        (s.holder == id && (s.moving || self.turn_on_end(w, s, 0) != Next::Stay))
            || (s.moving && s.moving_to == Some(id))
    }

    /// Rule 15: display `id` still has windows that go on by turn, or one
    /// moving off it. It stays until they have gone, so none lands on the
    /// user's screen as the display goes.
    pub fn turn_waits_on(&self, id: DisplayId) -> bool {
        self.turns
            .slots()
            .any(|(&w, s)| self.leaves_by_turn(id, w, s))
    }

    /// The move of `target` from display `from` to `to` starts (rules 9,
    /// 20, 22): [`Displays::transfer`] first, which refuses unless `from`
    /// holds the window, then the move's turn, so a refused move leaves no
    /// slot behind. Every move has a turn, so both sides hear it.
    pub fn turn_transfer(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        app: &str,
        now_ms: u64,
    ) -> Result<Transfer, String> {
        self.turn_transfer_on_review(from, to, target, app, now_ms, false)
    }

    /// Like [`Displays::turn_transfer`], allowing reclamation of a window
    /// verified physically stranded on an ended Review Display (#414).
    pub fn turn_transfer_on_review(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        app: &str,
        _now_ms: u64,
        stranded_review: bool,
    ) -> Result<Transfer, String> {
        let mut moved = if stranded_review {
            self.transfer_stranded_on_review(from, to, target)?
        } else {
            self.transfer(from, to, target)?
        };
        let w = target.window_id;
        self.turns.ensure_slot(w, from, target.pid, app);
        moved.move_token = self.turns.start_moving_to(w, to);
        Ok(moved)
    }

    /// Rules 2, 20, checked in the same step as a move of `window` from
    /// `from`: no input call of its holder's runs, no input call on the
    /// receiving display runs (for automatic moves), and the move the mover
    /// picked (`due`) is still what [`Displays::turn_next`] picks, with
    /// `from` still the holder. `None` for a move the user asked for.
    pub fn turn_still_due(
        &self,
        window: WindowId,
        from: DisplayId,
        due: Option<Next>,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        if self.turns.usage_of(from, window).inputs > 0 {
            return Err("its session is sending it input");
        }
        let Some(due) = due else {
            return Ok(());
        };
        let dest = match due {
            Next::To(to, _) | Next::Back(to, _) => Some(to),
            Next::Stay => None,
        };
        if dest.is_some_and(|to| self.turns.usage_of(to, window).inputs > 0) {
            return Err("its target session is sending input");
        }
        let held = self
            .turns
            .slot(window)
            .is_some_and(|s| s.holder == from && !s.moving);
        if held && self.turn_next(window, now_ms) == due {
            Ok(())
        } else {
            Err("it is no longer due to move")
        }
    }

    /// Display `waiter` asks for `window`, which `holder` has: one place in
    /// line per session (rule 8), so a session asking from another of its
    /// displays keeps its place.
    pub fn turn_join(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        now_ms: u64,
    ) -> u64 {
        self.turn_join_with_intent(window, holder, pid, app, waiter, Intent::default(), now_ms)
    }

    /// Like [`Displays::turn_join`], recording structured asker [`Intent`] (#412).
    #[allow(clippy::too_many_arguments)]
    pub fn turn_join_with_intent(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        intent: Intent,
        now_ms: u64,
    ) -> u64 {
        let ours: Vec<DisplayId> = self
            .turns
            .slot(window)
            .map(|s| {
                s.waiters
                    .iter()
                    .map(|w| w.display)
                    .filter(|&d| d == waiter || self.same_session(d, waiter))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(slot) = self.turns.slots.get_mut(&window) {
            let mut first = true;
            slot.waiters.retain_mut(|w| {
                if !ours.contains(&w.display) {
                    return true;
                }
                w.display = waiter;
                std::mem::replace(&mut first, false)
            });
        }
        self.turns
            .join_with_intent(window, holder, pid, app, waiter, intent, now_ms)
    }

    /// The non-default turns and returns, for the ledger: the session a
    /// window goes back to by its session key, which outlives a restart.
    pub fn turn_saved(&self) -> Vec<Saved> {
        let key = |id: DisplayId| {
            self.get(id)
                .and_then(|d| d.owner.as_ref())
                .map(|o| o.session_key.clone())
        };
        self.turns
            .slots()
            .filter(|(_, s)| {
                s.turn != Turn::Use
                    || s.purpose.is_some()
                    || s.away.is_some()
                    || s.from_key.is_some()
            })
            .map(|(&window, s)| Saved {
                holder: s.holder,
                window,
                pid: s.pid,
                app: s.app.clone(),
                turn: s.turn,
                from: s
                    .away
                    .as_ref()
                    .and_then(|a| key(a.from))
                    .or_else(|| s.from_key.clone()),
                purpose: s.purpose.clone(),
            })
            .collect()
    }

    /// Rule 21: session `key`'s saved turns back after a restart. Each
    /// comes back on the live display of the session that adopted the
    /// window's app, which gathers the window again. One no display of the
    /// session adopted is dropped: a window on a visit from an app another
    /// session started went back with that app. The session it goes back
    /// to stays a key until that session has a live display. The holder
    /// counts as having just used it, so nothing moves at once.
    pub fn turn_restore(&mut self, key: &str, saved: &[Saved], now_ms: u64) -> usize {
        let mut restored = 0;
        for s in saved {
            let Some(holder) = self
                .of_session(key)
                .into_iter()
                .find(|&id| self.get(id).is_some_and(|d| d.started.contains(&s.pid)))
            else {
                continue;
            };
            let next_slot_id = &mut self.turns.next_slot_id;
            let slot = self.turns.slots.entry(s.window).or_insert_with(|| {
                *next_slot_id += 1;
                Slot::new(*next_slot_id, holder, s.pid, &s.app)
            });
            slot.holder = holder;
            slot.pid = s.pid;
            if slot.app.is_empty() {
                slot.app = s.app.clone();
            }
            slot.turn = s.turn;
            slot.released = false;
            slot.purpose = s.purpose.clone();
            slot.yield_at_ms = None;
            slot.at_step_end = false;
            slot.away = None;
            slot.from_key = s.from.clone().filter(|f| f != key);
            let usage = self.turns.usage.entry((holder, s.window)).or_default();
            usage.last_touch_ms = Some(now_ms);
            usage.last_input_ms = Some(now_ms);
            restored += 1;
        }
        self.turn_resolve(now_ms);
        restored
    }

    /// A return saved across a restart goes back to its session once that
    /// session has a live display again. True when one did.
    pub fn turn_resolve(&mut self, now_ms: u64) -> bool {
        let found: Vec<(WindowId, DisplayId)> = self
            .turns
            .slots()
            .filter_map(|(&w, s)| {
                let d = self.for_session(s.from_key.as_deref()?)?;
                (d.is_live() && !self.same_session(d.id, s.holder)).then_some((w, d.id))
            })
            .collect();
        for &(w, from) in &found {
            if let Some(slot) = self.turns.slots.get_mut(&w) {
                slot.from_key = None;
                slot.away = Some(Away {
                    from,
                    since_ms: now_ms,
                    turn: Turn::Use,
                    purpose: None,
                    short_visit: false,
                    record: None,
                });
            }
        }
        !found.is_empty()
    }

    /// Every window due to move, with the display that has it now.
    pub fn turn_due(&self, now_ms: u64) -> Vec<(WindowId, DisplayId, Next)> {
        self.turns
            .slots()
            .map(|(&w, s)| (w, s.holder, self.turn_next(w, now_ms)))
            .filter(|(_, _, next)| *next != Next::Stay)
            .collect()
    }

    /// Complete a turn move ONLY if `expected_token` (when provided) still
    /// matches the slot's in-flight `move_token`, so an older transfer
    /// continuation can never overwrite a newer turn created after Take Back.
    /// When `from_lifetime` is provided, verifies the previous holder still
    /// has that exact display lifetime before saving it as the visit return
    /// destination or emitting departure events to it.
    #[allow(clippy::too_many_arguments)]
    pub fn turn_moved_if(
        &mut self,
        window: WindowId,
        to: DisplayId,
        why: Why,
        record: Option<Record>,
        now_ms: u64,
        expected_token: Option<u64>,
        from_lifetime: Option<u64>,
    ) -> bool {
        if let Some(tok) = expected_token
            && !self.turns.is_moving_token(window, tok)
        {
            return false;
        }
        self.turn_moved_inner(window, to, why, record, now_ms, from_lifetime);
        true
    }

    /// The window moved to `to` (rules 1, 9, 10, 11, 17): `to` has it at
    /// `use`, or at the turn it left with when it came back. A visit
    /// records the session it goes back to, once; `record` is that
    /// session's record of it before the move. Both sides hear it once.
    pub fn turn_moved(
        &mut self,
        window: WindowId,
        to: DisplayId,
        why: Why,
        record: Option<Record>,
        now_ms: u64,
    ) {
        self.turn_moved_inner(window, to, why, record, now_ms, None);
    }

    fn turn_moved_inner(
        &mut self,
        window: WindowId,
        to: DisplayId,
        why: Why,
        record: Option<Record>,
        now_ms: u64,
        from_lifetime: Option<u64>,
    ) {
        let to_peer = self.peer_of(to);
        let Some(slot) = self.turns.slots.get(&window) else {
            return;
        };
        let prev = slot.holder;
        let prev_live = self
            .get(prev)
            .is_some_and(|d| d.is_live() && from_lifetime.is_none_or(|lt| d.lifetime == lt));
        let prev_peer = prev_live.then(|| self.peer_of(prev)).flatten();
        let app = slot.app.clone();
        let prev_turn = slot.turn;
        let prev_purpose = slot.purpose.clone();
        let slot = self.turns.slots.get_mut(&window).expect("checked");
        let waiter_match = slot.waiters.iter().find(|w| w.display == to);
        let waiter_purpose = waiter_match.and_then(|w| w.purpose.clone());
        let waiter_is_short = (slot.moving_to == Some(to) && slot.moving_short_visit)
            || waiter_match.is_some_and(Waiter::is_short_visit);
        let back = slot.away.take_if(|a| a.from == to);
        if why == Why::User {
            slot.away = None;
        } else if why.visits() && slot.away.is_none() && back.is_none() && prev_live {
            slot.away = Some(Away {
                from: prev,
                since_ms: now_ms,
                turn: prev_turn,
                purpose: prev_purpose,
                short_visit: why == Why::ShortVisit || waiter_is_short,
                record,
            });
        } else if let Some(away) = slot.away.as_mut() {
            // A short waiter promoted while the window is already away on a
            // normal visit must still return to `away.from` when done rather
            // than handing the window straight to a waiting long task (#412).
            away.short_visit = why == Why::ShortVisit || waiter_is_short;
        }
        let went = slot.away.as_ref().is_some_and(|a| a.from == prev);
        slot.holder = to;
        slot.turn = back.as_ref().map_or(Turn::Use, |b| b.turn);
        slot.released = slot.turn == Turn::Free;
        slot.purpose = back
            .as_ref()
            .and_then(|b| b.purpose.clone())
            .or(waiter_purpose);
        slot.yield_at_ms = None;
        slot.at_step_end = false;
        slot.waiters.retain(|w| w.display != to);
        slot.moving = false;
        slot.moving_to = None;
        slot.moving_short_visit = false;
        slot.move_token = None;
        // A return saved across a restart whose session is not back: the
        // window counted as done with its holder, which gave it on.
        slot.from_key = None;
        self.turns.bump_move_epoch(prev);
        self.turns.bump_move_epoch(to);
        self.turns
            .usage
            .entry((to, window))
            .or_default()
            .last_touch_ms = Some(now_ms);
        let to_event = match &back {
            Some(b) => Event {
                to,
                w: window,
                app: app.clone(),
                ev: Ev::Back,
                why: None,
                peer: prev_peer,
                s: Some(now_ms.saturating_sub(b.since_ms) / 1000),
            },
            None => Event {
                to,
                w: window,
                app: app.clone(),
                ev: Ev::Got,
                why: Some(why),
                peer: None,
                s: None,
            },
        };
        self.turns.tell(to_event);
        if prev_live {
            self.turns.tell(Event {
                to: prev,
                w: window,
                app,
                ev: if went { Ev::Went } else { Ev::Left },
                why: Some(why),
                peer: to_peer,
                s: went.then_some(0),
            });
        }
    }

    /// The record display `from` had of the window before a visit, which
    /// it gets back when the window returns.
    pub fn turn_record(&self, window: WindowId) -> Option<Record> {
        self.turns.slot(window)?.away.as_ref()?.record.clone()
    }

    /// The holder's state for a waiter.
    fn turn_pst(&self, window: WindowId, slot: &Slot, now_ms: u64) -> Pst {
        if self.turn_holder(slot.holder).takeover {
            return Pst::User;
        }
        match slot.turn {
            Turn::Done => Pst::Done,
            Turn::Free => Pst::Free,
            Turn::Use => match self.turn_avail(window, now_ms) {
                Some(Avail::Visit) => Pst::Idle,
                _ => Pst::Use,
            },
        }
    }

    /// The `turns` entries display `reader` reads now: every window whose
    /// state involves it, or only `only`, and every change its session has
    /// not heard yet, which counts as heard from now on.
    pub fn turn_entries(
        &mut self,
        reader: DisplayId,
        only: Option<WindowId>,
        now_ms: u64,
    ) -> Vec<Entry> {
        let mine = |d: &Self, id: DisplayId| id == reader || d.same_session(id, reader);
        let (heard, kept): (Vec<Event>, Vec<Event>) = std::mem::take(&mut self.turns.events)
            .into_iter()
            .partition(|e| mine(self, e.to));
        self.turns.events = kept;
        let secs = |since: u64| now_ms.saturating_sub(since) / 1000;
        let mut entries: Vec<Entry> = Vec::new();
        for (&w, slot) in self.turns.slots() {
            let event = heard.iter().find(|e| e.w == w);
            if only.is_some_and(|o| o != w) && event.is_none() {
                continue;
            }
            let mut entry = if slot.holder == reader {
                let others: Vec<&Waiter> = slot
                    .waiters
                    .iter()
                    .filter(|x| x.display != reader)
                    .collect();
                let mut e = Entry::bare(w, &slot.app, St::of(slot.turn));
                e.n = others.len();
                let live_next = self.next_waiter(slot, now_ms);
                if let Some(first) = live_next.or_else(|| others.first().copied()) {
                    let peer_label = self.peer_of(first.display);
                    e.peer = peer_label.clone();
                    e.s = Some(secs(first.since_ms));
                }
                if let Some(next) = live_next
                    && (next.purpose.is_some() || next.expect_secs.is_some())
                {
                    e.want = Some(Want {
                        peer: self.peer_of(next.display).unwrap_or_default(),
                        purpose: next.purpose.clone(),
                        s: next.expect_secs,
                    });
                }
                e.from = slot
                    .away
                    .as_ref()
                    .filter(|a| a.from != reader)
                    .and_then(|a| self.peer_of(a.from));
                (e.n > 0 || e.from.is_some() || event.is_some()).then_some(e)
            } else if let Some(away) = slot.away.as_ref().filter(|a| a.from == reader) {
                let mut e = Entry::bare(w, &slot.app, St::Away);
                e.peer = self.peer_of(slot.holder);
                e.s = Some(secs(away.since_ms));
                e.purpose = slot.purpose.clone();
                e.eta = slot.eta_secs(now_ms);
                Some(e)
            } else if let Some(waiter) = slot.waiters.iter().find(|x| x.display == reader) {
                let mut e = Entry::bare(w, &slot.app, St::Wait);
                e.peer = self.peer_of(slot.holder);
                e.pst = Some(self.turn_pst(w, slot, now_ms));
                e.s = Some(secs(waiter.since_ms));
                e.purpose = slot.purpose.clone();
                e.eta = slot.eta_secs(now_ms);
                Some(e)
            } else {
                None
            };
            if entry.is_none()
                && let Some(event) = event
            {
                entry = Some(Entry::bare(
                    w,
                    &slot.app,
                    match event.ev {
                        Ev::Left => St::Gone,
                        Ev::Went => St::Away,
                        Ev::Got | Ev::Back => St::Use,
                    },
                ));
            }
            if let Some(mut e) = entry {
                if let Some(event) = event {
                    e.ev = Some(event.ev);
                    e.why = event.why;
                    if e.peer.is_none() {
                        e.peer = event.peer.clone();
                    }
                    if e.s.is_none() {
                        e.s = event.s;
                    }
                }
                entries.push(e);
            }
        }
        // A change to a window that has no slot left.
        for event in &heard {
            if entries.iter().any(|e| e.w == event.w) {
                continue;
            }
            let mut e = Entry::bare(
                event.w,
                &event.app,
                match event.ev {
                    Ev::Left => St::Gone,
                    Ev::Went => St::Away,
                    Ev::Got | Ev::Back => St::Use,
                },
            );
            e.peer = event.peer.clone();
            e.s = event.s;
            e.ev = Some(event.ev);
            e.why = event.why;
            entries.push(e);
        }
        entries
    }

    /// The `held` entry for window `window` of `app` that `held` names, at
    /// monotonic `now_ms`, read fresh from the holder's display: what
    /// launch_app says when the running app's window is with another live
    /// session. None for a Review Display, or a holder that has ended.
    pub fn turn_entry(
        &self,
        held: &Held,
        window: WindowId,
        app: &str,
        now_ms: u64,
    ) -> Option<Entry> {
        if held.place == Place::Review {
            return None;
        }
        let d = self.get(held.display).filter(|d| d.is_live())?;
        let owner = d.owner.as_ref()?;
        let status = self.holder_status_at(d.id, now_ms)?;
        let (pst, s) = holder_state(&status.liveness, d.takeover);
        let mut e = Entry::bare(window, app, St::Held);
        e.peer = Some(peer(&owner.client, &owner.title));
        e.pst = Some(match self.turns.slot(window).map(|s| s.turn) {
            Some(Turn::Free) => Pst::Free,
            Some(Turn::Done) => Pst::Done,
            _ => pst,
        });
        e.s = Some(s);
        if let Some(slot) = self.turns.slot(window) {
            e.purpose = slot.purpose.clone();
            e.eta = slot.eta_secs(now_ms);
        }
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EndReason, Origin, Owner, WindowTarget};

    const IDLE: u64 = IDLE_MS;

    fn owner(key: &str, client: &str, title: &str, connection: u64) -> Owner {
        Owner {
            session_key: key.into(),
            client: client.into(),
            title: title.into(),
            connection,
        }
    }

    /// Display 7 is Claude Code's, "Watch WeCom", holding WeCom's window;
    /// display 8 is Codex's, "Send report"; display 9 is Cursor's.
    fn sessions() -> Displays<()> {
        let mut d = Displays::default();
        d.add(
            7,
            "d7".into(),
            (800.0, 600.0),
            Some(owner("holder", "Claude Code", "Watch WeCom", 1)),
            (),
        );
        d.add(
            8,
            "d8".into(),
            (800.0, 600.0),
            Some(owner("asker", "Codex", "Send report", 2)),
            (),
        );
        d.add(
            9,
            "d9".into(),
            (800.0, 600.0),
            Some(owner("third", "Cursor", "Third", 3)),
            (),
        );
        d.get_mut(7).unwrap().claim(wecom(), Origin::Launched, None);
        d
    }

    fn wecom() -> WindowTarget {
        WindowTarget {
            pid: 30,
            window_id: 123,
        }
    }

    fn json(entries: &[Entry]) -> String {
        format!(r#""turns":{}"#, array(entries))
    }

    fn free() -> Usage {
        Usage::default()
    }

    fn at(touch: u64) -> Usage {
        Usage {
            last_touch_ms: Some(touch),
            ..Usage::default()
        }
    }

    fn mv(d: &mut Displays<()>, to: DisplayId, why: Why, now: u64) {
        d.turn_moved(123, to, why, None, now);
    }

    // Rule 1: one holder; a new holder starts at use, and arrival is use.
    #[test]
    fn rule_1_a_new_holder_starts_at_use_and_arrival_counts_as_use() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Done, 1_000);
        let slot = d.turns.slot(123).unwrap();
        assert_eq!((slot.holder, slot.turn), (8, Turn::Use));
        assert_eq!(d.turn_avail(123, 1_000 + IDLE - 1), Some(Avail::Busy));
        assert_eq!(d.turn_avail(123, 1_000 + IDLE), Some(Avail::Visit));
    }

    // Rule 1: a call that names the window without reading or acting on
    // it, as place_window or launch_app, counts as use.
    #[test]
    fn rule_1_a_call_that_names_the_window_counts_as_use() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Use);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        assert_eq!(d.turn_avail(123, IDLE), Some(Avail::Visit));
        d.turns.touch(7, 123, IDLE);
        assert_eq!(d.turn_avail(123, 2 * IDLE - 1), Some(Avail::Busy));
        assert_eq!(d.turn_avail(123, 2 * IDLE), Some(Avail::Visit));
    }

    // Rule 2: input in flight is Busy in every state.
    #[test]
    fn rule_2_input_in_flight_is_busy_in_every_state() {
        let mut u = free();
        u.start(Call::Input, 0);
        for turn in [Turn::Use, Turn::Free, Turn::Done] {
            for released in [false, true] {
                assert_eq!(
                    avail(turn, &u, released, Holder::default(), IDLE, 10 * IDLE),
                    Avail::Busy,
                    "{turn:?}"
                );
            }
        }
    }

    // Rule 3: use is Busy while a read runs, for the first 30 s of a wait
    // and for 30 s after the last call; Visit after that.
    #[test]
    fn rule_3_use_waits_for_reads_the_first_30_s_of_a_wait_and_30_s_after_a_call() {
        let h = Holder::default();
        let mut reading = free();
        reading.start(Call::Read, 0);
        assert_eq!(
            avail(Turn::Use, &reading, false, h, IDLE, IDLE * 5),
            Avail::Busy
        );
        let mut waiting = free();
        waiting.start(Call::Wait, 0);
        assert_eq!(
            avail(Turn::Use, &waiting, false, h, IDLE, IDLE - 1),
            Avail::Busy
        );
        assert_eq!(
            avail(Turn::Use, &waiting, false, h, IDLE, IDLE),
            Avail::Visit
        );
        assert_eq!(
            avail(Turn::Use, &at(100), false, h, IDLE, 100 + IDLE - 1),
            Avail::Busy
        );
        assert_eq!(
            avail(Turn::Use, &at(100), false, h, IDLE, 100 + IDLE),
            Avail::Visit
        );
        assert_eq!(avail(Turn::Use, &free(), false, h, IDLE, 0), Avail::Visit);
    }

    // Rule 4: free is Busy only for 30 s after the last input, and not at
    // all once free came after it; reads and waits never block.
    #[test]
    fn rule_4_free_waits_only_for_30_s_after_input_unless_released() {
        let h = Holder::default();
        let mut u = free();
        u.start(Call::Input, 0);
        u.end(Call::Input, 1_000);
        u.start(Call::Read, 1_000);
        u.start(Call::Wait, 1_000);
        assert_eq!(avail(Turn::Free, &u, false, h, IDLE, 2_000), Avail::Busy);
        assert_eq!(avail(Turn::Free, &u, true, h, IDLE, 2_000), Avail::Visit);
        assert_eq!(
            avail(Turn::Free, &u, false, h, IDLE, 1_000 + IDLE),
            Avail::Visit
        );
    }

    // Rule 5: done is Keep; input to a done window brings it back to use;
    // free is sticky but input clears its release.
    #[test]
    fn rule_5_done_is_keep_input_reverts_done_and_free_stays_free() {
        let h = Holder::default();
        assert_eq!(avail(Turn::Done, &at(0), false, h, IDLE, 1), Avail::Keep);
        let mut t = Turns::default();
        t.set_turn(7, 123, 30, "WeCom", Turn::Done);
        t.call_start(7, Some(123), Call::Input, 0);
        assert_eq!(t.slot(123).unwrap().turn, Turn::Use);
        t.set_turn(7, 123, 30, "WeCom", Turn::Free);
        assert!(t.slot(123).unwrap().released);
        t.call_start(7, None, Call::Input, 0);
        let slot = t.slot(123).unwrap();
        assert_eq!((slot.turn, slot.released), (Turn::Free, false));
    }

    // Rule 6: a Takeover of the holder's display reads User.
    #[test]
    fn rule_6_a_takeover_of_the_holder_reads_user() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.get_mut(7).unwrap().takeover = true;
        assert_eq!(d.turn_avail(123, 0), Some(Avail::User));
        assert_eq!(d.turn_next(123, 0), Next::Stay);
        let e = d.turn_entries(8, Some(123), 0);
        assert_eq!(e[0].pst, Some(Pst::User));
    }

    // Rule 7: a display-wide call counts for every window on it.
    #[test]
    fn rule_7_a_display_wide_call_counts_for_every_window() {
        let mut t = Turns::default();
        t.call_start(7, None, Call::Read, 0);
        assert_eq!(t.usage_of(7, 123).reads, 1);
        assert_eq!(t.usage_of(7, 456).reads, 1);
        t.call_end(7, None, Call::Read, 5);
        t.call_start(7, Some(123), Call::Input, 6);
        assert_eq!(t.usage_of(7, 123).inputs, 1);
        assert_eq!(t.usage_of(7, 456).inputs, 0);
    }

    // Rule 8: first come first served, one place per session; the window
    // moves only to a waiter in flight; a place outlives its call 120 s.
    #[test]
    fn rule_8_first_come_one_place_in_flight_only_and_places_last_120_s() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.turns.join(123, 7, 30, "WeCom", 9, 10);
        d.turns.join(123, 7, 30, "WeCom", 8, 20);
        assert_eq!(d.turns.slot(123).unwrap().waiters.len(), 2);
        assert_eq!(d.turn_next(123, 30), Next::To(8, Why::Done));
        d.turns.leave_call(123, 8, 40);
        assert_eq!(d.turn_next(123, 50), Next::To(9, Why::Done));
        d.turns.leave_call(123, 9, 40);
        assert_eq!(d.turn_next(123, 50), Next::Stay);
        d.turns.prune(40 + PLACE_MS);
        assert_eq!(d.turns.slot(123).unwrap().waiters.len(), 2);
        d.turns.prune(41 + PLACE_MS);
        assert!(d.turns.slot(123).unwrap().waiters.is_empty());
    }

    // Rule 9: a visit records the session it goes back to, once.
    #[test]
    fn rule_9_a_visit_records_one_from() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        assert_eq!(d.turn_next(123, 0), Next::To(8, Why::Free));
        mv(&mut d, 8, Why::Free, 0);
        d.turns.join(123, 8, 30, "WeCom", 9, IDLE);
        assert_eq!(d.turn_next(123, IDLE), Next::To(9, Why::Idle));
        mv(&mut d, 9, Why::Idle, IDLE);
        assert_eq!(d.turns.slot(123).unwrap().away.as_ref().unwrap().from, 7);
    }

    // Rule 10: when the taker is done or idle the window goes to the first
    // waiter in flight, else back to from, with no call from it.
    #[test]
    fn rule_10_after_the_taker_it_goes_to_a_waiter_else_back() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        assert_eq!(d.turn_next(123, IDLE - 1), Next::Stay);
        assert_eq!(d.turn_next(123, IDLE), Next::Back(7, Why::Idle));
        d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done);
        assert_eq!(d.turn_next(123, 1), Next::Back(7, Why::Done));
        d.turns.join(123, 8, 30, "WeCom", 9, 1);
        assert_eq!(d.turn_next(123, 1), Next::To(9, Why::Done));
    }

    // Rule 11: from asking takes a normal place; arriving there is back.
    #[test]
    fn rule_11_from_asking_takes_a_place_and_gets_it_back() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        d.turns.join(123, 8, 30, "WeCom", 9, 1);
        d.turns.join(123, 8, 30, "WeCom", 7, 2);
        d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done);
        assert_eq!(d.turn_next(123, 3), Next::To(9, Why::Done));
        d.turns.leave_call(123, 9, 3);
        assert_eq!(d.turn_next(123, 3), Next::To(7, Why::Done));
        mv(&mut d, 7, Why::Done, 3);
        let slot = d.turns.slot(123).unwrap();
        assert_eq!(
            (slot.holder, slot.turn, slot.away.is_none()),
            (7, Turn::Free, true)
        );
    }

    // Rule 12: done with nobody waiting and no from stays; from saying done
    // while away clears from.
    #[test]
    fn rule_12_done_alone_stays_and_from_done_clears_from() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        assert_eq!(d.turn_next(123, 0), Next::Stay);
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        assert!(d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done));
        assert!(d.turns.slot(123).unwrap().away.is_none());
        assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
    }

    // Rule 13: from's display ends: from clears.
    #[test]
    fn rule_13_froms_display_ending_clears_from() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        d.end(7, EndReason::Finished);
        d.turns.display_ended(7);
        assert!(d.turns.slot(123).unwrap().away.is_none());
        assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
    }

    // Rule 14: the holder's display ends with a waiter in flight: it goes to
    // the waiter, unless its Disposition is keep.
    #[test]
    fn rule_14_the_holders_end_passes_it_to_a_waiter_unless_kept() {
        let mut d = sessions();
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.end(7, EndReason::Finished);
        assert_eq!(d.turn_next(123, 0), Next::To(8, Why::End));
        d.get_mut(7)
            .unwrap()
            .records
            .get_mut(&123)
            .unwrap()
            .disposition = Some(Disposition::Keep);
        assert_eq!(d.turn_next(123, 0), Next::Stay);
    }

    // Rule 10 with an end: the taker's display ends, it goes back.
    #[test]
    fn rule_10_the_takers_end_sends_it_back() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        d.end(8, EndReason::Finished);
        d.turns.display_ended(8);
        assert_eq!(d.turn_next(123, 1), Next::Back(7, Why::End));
    }

    // Rule 15: the moved record goes back to from as it was.
    #[test]
    fn rule_15_from_gets_its_record_back() {
        let mut d = sessions();
        let record = d.get(7).unwrap().records.get(&123).cloned();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.turn_moved(123, 8, Why::Free, record.clone(), 0);
        assert_eq!(d.turn_record(123), record);
        assert_eq!(record.unwrap().origin, Origin::Launched);
    }

    // Rule 17: the user's words move it with no from.
    #[test]
    fn rule_17_the_users_words_leave_no_from() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        mv(&mut d, 9, Why::User, 1);
        assert!(d.turns.slot(123).unwrap().away.is_none());
    }

    // Rule 18: arrival is use, so a pull back needs idle or a stated turn.
    #[test]
    fn rule_18_no_pulling_without_end() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Done, 0);
        d.turns.join(123, 8, 30, "WeCom", 7, 1);
        assert_eq!(d.turn_next(123, 1), Next::Stay);
    }

    // Rule 19: a waiter whose session ends leaves every line; a holder in
    // its Disconnect Grace is Busy.
    #[test]
    fn rule_19_an_ended_waiter_leaves_and_a_holder_in_grace_is_busy() {
        let mut d = sessions();
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.turns.display_ended(8);
        assert!(d.turns.slot(123).unwrap().waiters.is_empty());
        let grace = Holder {
            grace: true,
            ..Holder::default()
        };
        assert_eq!(
            avail(Turn::Done, &free(), false, grace, IDLE, 0),
            Avail::Busy
        );
    }

    // Rule 20: one move at a time per window.
    #[test]
    fn rule_20_one_move_at_a_time() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.turns.set_moving(123, true);
        assert_eq!(d.turn_next(123, 0), Next::Stay);
        d.turns.set_moving(123, false);
        assert_eq!(d.turn_next(123, 0), Next::To(8, Why::Done));
    }

    #[test]
    fn avail_over_every_turn_and_usage() {
        let h = Holder::default();
        let mut input = free();
        input.start(Call::Input, 0);
        let mut read = free();
        read.start(Call::Read, 0);
        let mut wait = free();
        wait.start(Call::Wait, 0);
        let mut typed = free();
        typed.start(Call::Input, 0);
        typed.end(Call::Input, 0);
        let now = 1_000;
        let table = [
            // (usage, use, free, free released, done)
            (
                &free(),
                Avail::Visit,
                Avail::Visit,
                Avail::Visit,
                Avail::Keep,
            ),
            (&input, Avail::Busy, Avail::Busy, Avail::Busy, Avail::Busy),
            (&read, Avail::Busy, Avail::Visit, Avail::Visit, Avail::Keep),
            (&wait, Avail::Busy, Avail::Visit, Avail::Visit, Avail::Keep),
            (&typed, Avail::Busy, Avail::Busy, Avail::Visit, Avail::Keep),
        ];
        for (u, use_, free_, released, done) in table {
            assert_eq!(avail(Turn::Use, u, false, h, IDLE, now), use_, "{u:?}");
            assert_eq!(avail(Turn::Free, u, false, h, IDLE, now), free_, "{u:?}");
            assert_eq!(avail(Turn::Free, u, true, h, IDLE, now), released, "{u:?}");
            assert_eq!(avail(Turn::Done, u, false, h, IDLE, now), done, "{u:?}");
        }
    }

    /// The plan's eight examples, byte for byte.
    #[test]
    fn the_plans_examples_serialize_byte_for_byte() {
        let mut d = sessions();
        // Holder, someone waits.
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        d.turns.call_start(7, Some(123), Call::Read, 0);
        assert_eq!(
            json(&d.turn_entries(7, None, 40_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"use","n":1,"peer":"Codex · Send report","s":40}]"#
        );
        // Waiter.
        assert_eq!(
            json(&d.turn_entries(8, None, 40_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"wait","peer":"Claude Code · Watch WeCom","pst":"use","s":40}]"#
        );
        d.turns.call_end(7, Some(123), Call::Read, 40_000);
        // Watcher marks it free; the window is taken.
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        assert_eq!(d.turn_next(123, 40_000), Next::To(8, Why::Free));
        mv(&mut d, 8, Why::Free, 40_000);
        assert_eq!(
            json(&d.turn_entries(7, None, 40_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"away","peer":"Codex · Send report","s":0,"ev":"went","why":"free"}]"#
        );
        // Taker, arrived; then later replies.
        assert_eq!(
            json(&d.turn_entries(8, None, 40_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"use","from":"Claude Code · Watch WeCom","ev":"got","why":"free"}]"#
        );
        assert_eq!(
            json(&d.turn_entries(8, None, 41_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"use","from":"Claude Code · Watch WeCom"}]"#
        );
        // Watcher, still away.
        assert_eq!(
            json(&d.turn_entries(7, None, 135_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"away","peer":"Codex · Send report","s":95}]"#
        );
        // The taker goes idle: back.
        assert_eq!(d.turn_next(123, 158_000), Next::Back(7, Why::Idle));
        mv(&mut d, 7, Why::Idle, 158_000);
        assert_eq!(
            json(&d.turn_entries(7, None, 158_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"free","peer":"Codex · Send report","s":118,"ev":"back"}]"#
        );
        assert_eq!(
            json(&d.turn_entries(8, None, 158_000)),
            r#""turns":[{"w":123,"app":"WeCom","st":"gone","peer":"Claude Code · Watch WeCom","ev":"left","why":"idle"}]"#
        );
        // Heard once: nothing more to either.
        assert!(d.turn_entries(7, None, 159_000).is_empty());
        assert!(d.turn_entries(8, None, 159_000).is_empty());
    }

    #[test]
    fn notes_go_only_with_got_and_back() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        let taker = d.turn_entries(8, None, 0);
        assert_eq!(
            notes(&taker).unwrap(),
            "It changed while away: look before you act. Pass turn: done when you finish; it goes back to Claude Code · Watch WeCom."
        );
        assert_eq!(notes(&d.turn_entries(7, None, 0)), None);
        assert_eq!(notes(&d.turn_entries(8, None, 1)), None);
    }

    #[test]
    fn only_names_one_window_but_changes_ride_on_any_reply() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        assert!(d.turn_entries(7, Some(999), 0).is_empty());
        assert_eq!(d.turn_entries(7, Some(123), 0).len(), 1);
        mv(&mut d, 8, Why::Done, 0);
        let e = d.turn_entries(7, Some(999), 0);
        assert_eq!((e[0].st, e[0].ev), (St::Gone, Some(Ev::Left)));
    }

    #[test]
    fn no_entry_for_a_window_nobody_else_wants() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        assert!(d.turn_entries(7, None, 0).is_empty());
        assert!(d.turn_entries(8, None, 0).is_empty());
        d.turns.prune(0);
        assert!(d.turns.slot(123).is_some(), "a free window keeps its turn");
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Use);
        d.turns.prune(0);
        assert!(d.turns.slot(123).is_none());
    }

    #[test]
    fn saved_turns_come_back() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        d.turns.set_turn(8, 456, 31, "Notes", Turn::Done);
        assert_eq!(
            d.turn_saved(),
            vec![
                Saved {
                    holder: 8,
                    window: 123,
                    pid: 30,
                    app: "WeCom".into(),
                    turn: Turn::Use,
                    from: Some("holder".into()),
                    purpose: None,
                },
                Saved {
                    holder: 8,
                    window: 456,
                    pid: 31,
                    app: "Notes".into(),
                    turn: Turn::Done,
                    from: None,
                    purpose: None,
                },
            ]
        );
    }

    /// The app restarted: displays 17 ("asker") and 18 ("holder") are new,
    /// and each adopted the apps its session started.
    fn restarted() -> Displays<()> {
        let mut d = Displays::default();
        d.add(
            17,
            "d17".into(),
            (800.0, 600.0),
            Some(owner("asker", "Codex", "Send report", 4)),
            (),
        );
        d.get_mut(17).unwrap().started.insert(30);
        d
    }

    fn saved(window: WindowId, pid: i32, turn: Turn, from: Option<&str>) -> Saved {
        Saved {
            holder: 8,
            window,
            pid,
            app: "WeCom".into(),
            turn,
            from: from.map(str::to_string),
            purpose: None,
        }
    }

    // Rule 21: a saved turn comes back on the display that adopted its
    // app; one whose app went home with another session is dropped.
    #[test]
    fn rule_21_a_turn_comes_back_where_its_app_was_adopted() {
        let mut d = restarted();
        let turns = [
            saved(123, 30, Turn::Free, None),
            // A visit to an app the "holder" session started: it went back
            // with that app.
            saved(456, 31, Turn::Use, Some("holder")),
        ];
        assert_eq!(d.turn_restore("asker", &turns, 1_000), 1);
        let slot = d.turns.slot(123).unwrap();
        assert_eq!((slot.holder, slot.turn), (17, Turn::Free));
        assert!(d.turns.slot(456).is_none());
        // Another session's saved turns never land on its display.
        let mut d = restarted();
        assert_eq!(d.turn_restore("holder", &turns, 1_000), 0);
    }

    // Rule 21: nothing moves right after a restart: the holder counts as
    // having just used the window, in use and free alike.
    #[test]
    fn rule_21_nothing_moves_right_after_a_restart() {
        for turn in [Turn::Use, Turn::Free] {
            let mut d = restarted();
            d.turn_restore("asker", &[saved(123, 30, turn, None)], 1_000);
            assert_eq!(d.turn_avail(123, 1_000 + IDLE - 1), Some(Avail::Busy));
            assert_eq!(d.turn_avail(123, 1_000 + IDLE), Some(Avail::Visit));
        }
    }

    // Rule 21: the session a window goes back to is kept by key until it
    // has a live display again, whichever session comes back first.
    #[test]
    fn rule_21_the_return_waits_for_its_session() {
        let mut d = restarted();
        d.turn_restore("asker", &[saved(123, 30, Turn::Use, Some("holder"))], 0);
        let slot = d.turns.slot(123).unwrap();
        assert!(slot.away.is_none());
        assert_eq!(slot.from_key.as_deref(), Some("holder"));
        assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
        // It survives another restart.
        assert_eq!(
            d.turn_saved()[0].from.as_deref(),
            Some("holder"),
            "a pending return is saved again"
        );
        d.add(
            18,
            "d18".into(),
            (800.0, 600.0),
            Some(owner("holder", "Claude Code", "Watch WeCom", 5)),
            (),
        );
        assert!(d.turn_resolve(IDLE));
        let slot = d.turns.slot(123).unwrap();
        assert_eq!(slot.away.as_ref().map(|a| a.from), Some(18));
        assert_eq!(slot.from_key, None);
        assert_eq!(d.turn_next(123, IDLE * 2), Next::Back(18, Why::Idle));
    }

    // Rule 21: a session that is never back: the window counts as done
    // with its holder, and a waiter's visit forfeits the return.
    #[test]
    fn rule_21_a_session_never_back_leaves_it_with_its_holder() {
        let mut d = restarted();
        d.add(
            19,
            "d19".into(),
            (800.0, 600.0),
            Some(owner("third", "Cursor", "Third", 6)),
            (),
        );
        d.turn_restore("asker", &[saved(123, 30, Turn::Use, Some("holder"))], 0);
        d.turns.join(123, 17, 30, "WeCom", 19, IDLE);
        assert_eq!(d.turn_next(123, IDLE), Next::To(19, Why::Idle));
        d.turn_moved(123, 19, Why::Idle, None, IDLE);
        let slot = d.turns.slot(123).unwrap();
        assert_eq!(slot.from_key, None);
        assert_eq!(slot.away.as_ref().map(|a| a.from), Some(17));
    }

    // Rule 22: Take Back ends the turn and the return: nothing pulls the
    // user's window back onto an agent display, and the display that had
    // it has nothing left to give.
    #[test]
    fn rule_22_take_back_ends_the_turn() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        let moved = d.transfer(7, 8, wecom()).unwrap();
        d.finish_transfer(&moved);
        mv(&mut d, 8, Why::Free, 0);
        assert_eq!(d.turn_next(123, IDLE * 2), Next::Back(7, Why::Idle));
        d.give_back(8, wecom()).unwrap();
        assert!(d.turns.slot(123).is_none());
        assert!(d.turn_entries(7, None, IDLE).is_empty(), "no stale went");
        assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
        assert!(d.transfer(8, 7, wecom()).is_err(), "taken back");
        assert!(d.transfer(7, 9, wecom()).is_err(), "given away before");
    }

    // Rule 22: a window that closed, or left its holder on its own, has
    // no turn left.
    #[test]
    fn rule_22_a_window_its_holder_lets_go_has_no_turn() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.forget_on(8, 123);
        assert!(d.turns.slot(123).is_some(), "only its holder's word counts");
        d.forget_on(7, 123);
        assert!(d.turns.slot(123).is_none());
    }

    // Rule 22: a turn move only takes a window its `from` display holds,
    // and a refused move leaves no slot behind.
    #[test]
    fn rule_22_a_move_only_takes_a_window_from_its_holder() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        assert_eq!(d.turn_next(123, IDLE), Next::To(8, Why::Free));
        // Display 7 let the window go while a move waited.
        d.forget_on(7, 123);
        assert!(d.transfer(7, 8, wecom()).is_err());
        assert!(d.turn_transfer(7, 8, wecom(), "WeCom", IDLE).is_err());
        assert!(d.turns.slot(123).is_none(), "no slot recreated");
        assert!(!d.get(8).unwrap().records.contains_key(&123));
        // Display 9 never had it.
        assert!(d.turn_transfer(9, 8, wecom(), "WeCom", IDLE).is_err());
        assert!(d.turns.slot(123).is_none());
        // One it holds moves, with its turn.
        d.get_mut(7).unwrap().claim(wecom(), Origin::Launched, None);
        let moved = d.turn_transfer(7, 8, wecom(), "WeCom", IDLE).unwrap();
        assert!(d.turns.slot(123).is_some_and(|s| s.holder == 7 && s.moving));
        d.finish_transfer(&moved);
        assert!(d.get(8).unwrap().records.contains_key(&123));
    }

    // Rule 22: dismissing a taker's display keeps it while a visited
    // window goes back; once removed, no slot of it is left, and a new
    // display that reuses its id moves nothing and has nothing to give.
    #[test]
    fn rule_22_no_turn_outlives_its_display() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 0).unwrap();
        d.finish_transfer(&moved);
        mv(&mut d, 8, Why::Free, 0);
        d.turns.set_turn(8, 456, 31, "Notes", Turn::Done);
        d.end(8, EndReason::ClosedByUser);
        d.turns.display_ended(8);
        assert!(d.turn_waits_on(8), "the visit goes back first");
        assert!(!d.turn_waits_on(7));
        // Dismissal sends Notes home: its turn goes.
        d.turns.forget_held(8, 456);
        assert!(d.turns.slot(456).is_none());
        d.remove(8);
        assert!(d.turns.slot(123).is_none());
        assert!(!d.turns.active());
        d.add(
            8,
            "d8".into(),
            (800.0, 600.0),
            Some(owner("reuser", "Gemini CLI", "New", 4)),
            (),
        );
        assert!(d.turn_due(IDLE * 3).is_empty(), "nothing moves");
        assert!(d.turn_entries(8, None, IDLE).is_empty());
        assert!(d.turn_entries(7, None, IDLE).is_empty());
        assert!(d.turn_transfer(8, 7, wecom(), "WeCom", IDLE).is_err());
        assert!(d.turns.slot(123).is_none());
    }

    // Rules 2, 20: right before a move, the mover's pick still stands and
    // no input call runs; the user's word waits only for input.
    #[test]
    fn rule_20_a_move_checks_again_in_its_own_step() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        let due = d.turn_next(123, IDLE);
        assert_eq!(due, Next::To(8, Why::Free));
        assert_eq!(d.turn_still_due(123, 7, Some(due), IDLE), Ok(()));
        d.turns.call_start(7, Some(123), Call::Input, IDLE);
        assert!(d.turn_still_due(123, 7, Some(due), IDLE).is_err());
        assert!(d.turn_still_due(123, 7, None, IDLE).is_err());
        d.turns.call_end(7, Some(123), Call::Input, IDLE);
        // Input took the free back: the pick no longer stands.
        assert!(d.turn_still_due(123, 7, Some(due), IDLE).is_err());
        assert_eq!(d.turn_still_due(123, 7, None, IDLE), Ok(()));
        assert!(d.turn_still_due(123, 9, Some(due), IDLE * 3).is_err());
    }

    // Rule 15: the windows a display's end moves on by turn are the ones
    // dismissing it leaves alone.
    #[test]
    fn rule_15_dismissal_leaves_a_visit_to_go_back() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        d.turns.join(123, 7, 30, "WeCom", 8, 0);
        mv(&mut d, 8, Why::Free, 0);
        d.turns.set_turn(8, 456, 31, "Notes", Turn::Done);
        assert_eq!(d.turn_leaving(8), vec![123]);
        d.end(8, EndReason::ClosedByUser);
        d.turns.display_ended(8);
        assert_eq!(d.turn_leaving(8), vec![123]);
        assert_eq!(d.turn_next(123, 0), Next::Back(7, Why::End));
        assert!(d.turn_leaving(7).is_empty());
    }

    // Rule 15: a window moving off a display when it is dismissed is left
    // to its move, never sent home.
    #[test]
    fn rule_15_dismissal_leaves_a_window_mid_move() {
        let mut d = sessions();
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Use);
        d.turns.set_moving(123, true);
        assert_eq!(d.turn_leaving(7), vec![123]);
        assert!(d.turn_waits_on(7));
        d.turns.set_moving(123, false);
        assert!(d.turn_leaving(7).is_empty());
        assert!(!d.turn_waits_on(7));
    }

    // Rule 8: one place per session, whichever of its displays asks.
    #[test]
    fn rule_8_one_place_per_session() {
        let mut d = sessions();
        d.add(
            10,
            "d10".into(),
            (800.0, 600.0),
            Some(owner("asker", "Codex", "Send report", 2)),
            (),
        );
        d.turn_join(123, 7, 30, "WeCom", 9, 0);
        d.turn_join(123, 7, 30, "WeCom", 8, 1_000);
        d.turn_join(123, 7, 30, "WeCom", 10, 2_000);
        let waiters: Vec<_> = d
            .turns
            .slot(123)
            .unwrap()
            .waiters
            .iter()
            .map(|w| (w.display, w.since_ms))
            .collect();
        assert_eq!(waiters, vec![(9, 0), (10, 1_000)]);
    }

    // A session moving the window between its own displays keeps its turn
    // on the display that has it now.
    #[test]
    fn a_move_between_own_displays_takes_the_turn_along() {
        let mut d = sessions();
        d.add(
            10,
            "d10".into(),
            (800.0, 600.0),
            Some(owner("holder", "Claude Code", "Watch WeCom", 1)),
            (),
        );
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        let moved = d.move_between(7, 10, wecom(), true).unwrap();
        assert_eq!(d.turns.slot(123).unwrap().holder, 10);
        d.undo_move(moved);
        assert_eq!(d.turns.slot(123).unwrap().holder, 7);
    }

    #[test]
    fn a_launch_reads_held_with_the_holders_state() {
        let mut d = sessions();
        d.sessions.note_call_start("holder", 5_000);
        let held = d.held_by(8, wecom(), Some(7)).unwrap();
        let entry = d.turn_entry(&held, 123, "WeCom", 50_000).unwrap();
        assert_eq!(
            json(&[entry]),
            r#""turns":[{"w":123,"app":"WeCom","st":"held","peer":"Claude Code · Watch WeCom","pst":"use","s":45}]"#
        );
        d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
        let entry = d.turn_entry(&held, 123, "WeCom", 50_000).unwrap();
        assert_eq!(entry.pst, Some(Pst::Free));
    }

    #[test]
    fn the_idle_line_is_thirty_seconds() {
        let idle = |secs| holder_state(&Liveness::Idle { idle_secs: secs }, false);
        assert_eq!(idle(29), (Pst::Use, 29));
        assert_eq!(idle(30), (Pst::Idle, 30));
        assert_eq!(
            holder_state(&Liveness::InFlight { busy_secs: 300 }, false),
            (Pst::Use, 300)
        );
    }

    #[test]
    fn no_held_entry_for_a_review_display() {
        let mut d = sessions();
        assert!(d.held_by(7, wecom(), Some(7)).is_none());
        d.end(7, EndReason::Finished);
        let held = d.held_by(8, wecom(), Some(7)).unwrap();
        assert_eq!(held.place, Place::Review);
        assert_eq!(d.turn_entry(&held, 123, "WeCom", 0), None);
    }

    #[test]
    fn peer_cuts_the_title_at_forty_characters_and_escapes_text() {
        let long = "Compare the quarterly numbers across all regional offices";
        assert_eq!(
            peer("Codex", long),
            "Codex · Compare the quarterly numbers across all"
        );
        assert_eq!(peer("Codex", "Book flights  "), "Codex · Book flights");
        let mut entry = Entry::bare(1, "Say \"hi\"", St::Held);
        entry.peer = Some(peer("Codex", "任务"));
        let parsed: Value = serde_json::from_str(&entry.json()).unwrap();
        assert_eq!(parsed["app"], "Say \"hi\"");
        assert_eq!(parsed["peer"], "Codex · 任务");
        assert_eq!(value(&[entry])[0]["st"], "held");
    }

    #[test]
    fn stale_transfer_cleanup_never_mutates_replaced_source_or_newer_turn_moving() {
        let mut d = sessions();
        // Transfer `wecom` from display 7 to display 8.
        let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 100).unwrap();
        let old_tok = moved.move_token.expect("turn_transfer issues move token");
        assert!(d.turns.slot(123).unwrap().moving);

        // Display 7 is removed and replaced by a new display with the same id (new lifetime).
        d.end(7, EndReason::Finished);
        d.remove(7);
        d.add(
            7,
            "Replacement 7".into(),
            (1280.0, 800.0),
            Some(owner("other", "Codex", "Fresh", 99)),
            (),
        );

        // Take Back forgets the old turn slot; a new turn starts moving for the same window.
        d.turns.forget(123);
        d.turn_join(123, 8, 30, "WeCom", 7, 200);
        let new_tok = d.turns.start_moving(123).unwrap();
        assert_ne!(old_tok, new_tok);
        assert!(d.turns.slot(123).unwrap().moving);

        // Stale rollback + stale stop_moving + stale turn_moved_if must NOT
        // restore `wecom` onto replaced display 7, must NOT clear the new
        // turn's `moving` flag, and must NOT overwrite the newer turn's holder.
        assert!(!d.turns.is_moving_token(123, old_tok));
        assert!(d.turns.is_moving_token(123, new_tok));
        assert!(
            !d.turn_moved_if(123, 8, Why::User, None, 250, Some(old_tok), None),
            "stale move token must not complete a newer turn"
        );
        d.undo_transfer(moved);
        d.turns.stop_moving(123, old_tok);
        assert!(
            !d.get(7).unwrap().records.contains_key(&123),
            "replacement source display must not be mutated by stale rollback"
        );
        assert!(
            d.turns.slot(123).unwrap().moving,
            "stale move token must not clear newer turn's moving flag"
        );
        assert!(d.turn_moved_if(123, 8, Why::User, None, 300, Some(new_tok), None));
        assert!(!d.turns.slot(123).unwrap().moving);
    }

    #[test]
    fn stale_waiter_token_and_replaced_source_display_are_never_mutated() {
        let mut d = sessions();
        let old_src_lt = d.get(7).unwrap().lifetime;
        let saved_record = d.get(7).unwrap().records.get(&123).cloned();
        let old_wait_tok = d.turn_join(123, 7, 30, "WeCom", 8, 100);
        // Take Back replaces the turn slot and a fresh waiter joins for display 8.
        d.turns.forget(123);
        let new_wait_tok = d.turn_join(123, 7, 30, "WeCom", 8, 150);
        assert_ne!(old_wait_tok, new_wait_tok);
        assert!(
            !d.turns.leave_call_token(123, 8, old_wait_tok, 160),
            "stale waiter token must not mark a newer waiter inactive"
        );
        assert!(
            d.turns
                .slot(123)
                .unwrap()
                .waiters
                .iter()
                .find(|w| w.display == 8)
                .unwrap()
                .in_flight
        );

        // Start a visit transfer: `turn_transfer` must preserve `new_wait_tok`
        // so rollback/mover failure cleanup with that token marks the waiter
        // inactive instead of missing due to token rotation.
        let moved = d
            .turn_transfer(7, 8, wecom(), "WeCom", 200)
            .expect("transfer starts");
        assert_eq!(moved.from_lifetime, old_src_lt);
        assert_eq!(
            d.turns.waiter_token(123, 8),
            Some(new_wait_tok),
            "turn_transfer must not rotate an existing waiter's call_token"
        );
        // Simulate failure rollback with the captured token, then re-join and
        // run the source-replacement completion check.
        assert!(d.turns.leave_call_token(123, 8, new_wait_tok, 210));
        assert!(
            !d.turns
                .slot(123)
                .unwrap()
                .waiters
                .iter()
                .find(|w| w.display == 8)
                .unwrap()
                .in_flight
        );
        d.undo_transfer(moved);
        d.turns
            .stop_moving(123, d.turns.slot(123).unwrap().move_token.unwrap());
        let retry_tok = d.turn_join(123, 7, 30, "WeCom", 8, 220);
        let moved = d
            .turn_transfer(7, 8, wecom(), "WeCom", 230)
            .expect("retry transfer starts");
        assert_eq!(d.turns.waiter_token(123, 8), Some(retry_tok));
        d.end(7, EndReason::Finished);
        d.remove(7);
        d.add(
            7,
            "Replacement 7".into(),
            (1280.0, 800.0),
            Some(owner("new-src", "Claude", "FreshSrc", 99)),
            (),
        );
        assert_ne!(d.get(7).unwrap().lifetime, old_src_lt);
        d.finish_transfer(&moved);
        assert!(d.turn_moved_if(
            123,
            8,
            Why::Free,
            saved_record,
            250,
            moved.move_token,
            Some(old_src_lt),
        ));
        assert!(
            d.turns.slot(123).unwrap().away.is_none(),
            "replacement display reusing source id must not become return destination"
        );
        assert!(
            d.turns.events.iter().all(|e| e.to != 7),
            "replacement display reusing source id must not receive departure events"
        );

        // If the destination also ends while the source was already removed,
        // stopping the move and forgetting the dead-source slot leaves no
        // stranded slot pointing at the removed source ID.
        d.add(
            9,
            "Dest 9".into(),
            (1280.0, 800.0),
            Some(owner("dst9", "Codex", "Dest9", 3)),
            (),
        );
        let src8_lt = d.get(8).unwrap().lifetime;
        let tok9 = d.turn_join(123, 8, 30, "WeCom", 9, 300);
        let moved9 = d
            .turn_transfer(8, 9, wecom(), "WeCom", 310)
            .expect("transfer to 9 starts");
        assert_eq!(d.turns.waiter_token(123, 9), Some(tok9));
        d.end(8, EndReason::Finished);
        d.remove(8);
        d.end(9, EndReason::Finished);
        assert!(d.get(8).is_none_or(|disp| disp.lifetime != src8_lt));
        if let Some(mtok) = moved9.move_token {
            d.turns.stop_moving(123, mtok);
        }
        d.turns.forget(123);
        assert!(
            d.turns.slot(123).is_none(),
            "dead source + ended destination cleanup must leave no stranded slot"
        );
    }

    #[test]
    fn structured_intent_and_holder_promise_ride_on_turns_entries() {
        let mut d = sessions();
        let w = 42;
        d.turns.set_turn_with(
            7,
            w,
            30,
            "Outlook",
            Turn::Free,
            Promise {
                in_seconds: Some(90),
                at_step_end: false,
            },
            Some("batch:   save   mail   attachments and more than forty characters total"),
            1_000,
        );
        // Purpose is normalized and capped at 40 chars.
        let holder_purpose = d
            .turns
            .slot(w)
            .unwrap()
            .purpose
            .as_deref()
            .unwrap()
            .to_string();
        assert_eq!(holder_purpose.chars().count(), PURPOSE_MAX);
        assert!(holder_purpose.starts_with("batch: save mail attachments"));

        // Asker joins with intent (long task, 120 s).
        let intent = Intent::from_raw(Some("export quarterly report"), Some(120));
        d.turn_join_with_intent(w, 7, 30, "Outlook", 8, intent, 10_000);
        // Holder is still busy within its 90 s promise.
        d.turns.touch(7, w, 10_000);
        assert_eq!(d.turn_next(w, 10_000), Next::Stay);

        // Waiter sees holder's purpose and remaining eta (~81 s).
        let waiter_entries = d.turn_entries(8, Some(w), 10_000);
        assert_eq!(waiter_entries.len(), 1);
        assert_eq!(waiter_entries[0].pst, Some(Pst::Use));
        assert_eq!(waiter_entries[0].eta, Some(81));
        assert_eq!(
            waiter_entries[0].purpose.as_deref(),
            Some(holder_purpose.as_str())
        );
        let waiter_json = waiter_entries[0].json();
        assert!(waiter_json.contains(r#""eta":81"#), "{waiter_json}");
        assert!(waiter_json.contains(r#""purpose":"#), "{waiter_json}");

        // Holder sees waiter's structured `want: {peer, purpose, s}`.
        let holder_entries = d.turn_entries(7, Some(w), 10_000);
        assert_eq!(holder_entries.len(), 1);
        let want = holder_entries[0].want.as_ref().expect("want present");
        assert_eq!(want.purpose.as_deref(), Some("export quarterly report"));
        assert_eq!(want.s, Some(120));
        let holder_json = holder_entries[0].json();
        assert!(
            holder_json.contains(
                r#""want":{"peer":"Codex · Send report","purpose":"export quarterly report","s":120}"#
            ),
            "{holder_json}"
        );

        // Once the 90 s promise matures (at 91_000 ms), the window yields even
        // though the holder touched it 1 s earlier.
        d.turns.touch(7, w, 90_000);
        assert_eq!(d.turn_next(w, 91_000), Next::To(8, Why::Free));
    }

    #[test]
    fn at_step_end_promise_yields_right_after_input_finishes() {
        let mut d = sessions();
        let w = 43;
        d.turns.call_start(7, Some(w), Call::Input, 1_000);
        d.turns.set_turn_with(
            7,
            w,
            30,
            "WeCom",
            Turn::Free,
            Promise {
                in_seconds: None,
                at_step_end: true,
            },
            Some("sending reply"),
            1_000,
        );
        d.turn_join_with_intent(w, 7, 30, "WeCom", 8, Intent::default(), 1_100);
        // Never cuts short the in-flight input call.
        assert_eq!(d.turn_next(w, 1_100), Next::Stay);
        assert_eq!(d.turn_entries(8, Some(w), 1_100)[0].eta, Some(0));

        // The moment the input call ends, yields immediately (no 30 s delay).
        d.turns.call_end(7, Some(w), Call::Input, 1_200);
        assert_eq!(d.turn_next(w, 1_200), Next::To(8, Why::Free));
    }

    #[test]
    fn short_visit_jumps_in_between_steps_and_returns_automatically() {
        let mut d = sessions();
        let w = 44;
        // Holder 7 just touched the window 2 s ago (normally waits 30 s idle).
        d.turns.touch(7, w, 10_000);
        // Long waiter 8 joins first (120 s): must wait.
        d.turn_join_with_intent(
            w,
            7,
            30,
            "Outlook",
            8,
            Intent::from_raw(Some("long export"), Some(120)),
            11_000,
        );
        assert_eq!(d.turn_next(w, 12_000), Next::Stay);

        // Short waiter 9 joins (10 s <= 30 s): jumps in right between steps!
        d.turn_join_with_intent(
            w,
            7,
            30,
            "Outlook",
            9,
            Intent::from_raw(Some("1 click"), Some(10)),
            12_000,
        );
        assert_eq!(d.turn_next(w, 12_000), Next::To(9, Why::ShortVisit));

        // Holder's `want` names the actual next taker (`pick_waiter` picks short waiter 9).
        let holder_entries = d.turn_entries(7, Some(w), 12_000);
        assert_eq!(
            holder_entries[0]
                .want
                .as_ref()
                .and_then(|x| x.purpose.as_deref()),
            Some("1 click")
        );

        // Once long waiter 8 reaches the 60 s anti-starvation floor (71_000 ms),
        // short waiter 9 can no longer jump ahead and holder's `want` points to 8.
        d.turns.touch(7, w, 70_000);
        assert_eq!(d.turn_next(w, 71_000), Next::Stay);
        let starved_entries = d.turn_entries(7, Some(w), 71_000);
        assert_eq!(
            starved_entries[0]
                .want
                .as_ref()
                .and_then(|x| x.purpose.as_deref()),
            Some("long export")
        );

        // Reset time to before starvation (12_000 ms) so short visit 9 takes the window.
        assert_eq!(d.turn_next(w, 12_000), Next::To(9, Why::ShortVisit));

        // Never interrupts an in-flight input or read call.
        d.turns.call_start(7, Some(w), Call::Input, 12_000);
        assert_eq!(d.turn_next(w, 12_000), Next::Stay);
        d.turns.call_end(7, Some(w), Call::Input, 12_100);
        assert_eq!(d.turn_next(w, 12_100), Next::To(9, Why::ShortVisit));

        // Moving with ShortVisit records `away` back to 7 and adopts 9's purpose.
        d.turn_moved(w, 9, Why::ShortVisit, None, 12_100);
        assert_eq!(d.turns.slot(w).unwrap().away.as_ref().unwrap().from, 7);
        assert_eq!(d.turns.slot(w).unwrap().purpose.as_deref(), Some("1 click"));

        // Even while long waiter 8 IS STILL IN FLIGHT, finishing a ShortVisit
        // (`done` or display end) MUST return the window to holder 7, never hand
        // an actively-used window straight to long waiter 8.
        d.turns.set_turn(9, w, 30, "Outlook", Turn::Done);
        assert_eq!(d.turn_next(w, 12_300), Next::Back(7, Why::Done));
        assert_eq!(
            d.turn_on_end(w, d.turns.slot(w).unwrap(), 12_300),
            Next::Back(7, Why::End)
        );

        // Even when a short waiter jumps ahead of a long waiter on a Free
        // window (`Why::Free`), finishing the short visit returns to holder 7
        // before long waiter 8.
        let mut d2 = sessions();
        let w2 = 47;
        d2.turns.set_turn(7, w2, 30, "Outlook", Turn::Free);
        d2.turn_join_with_intent(
            w2,
            7,
            30,
            "Outlook",
            8,
            Intent::from_raw(Some("long export"), Some(120)),
            10_000,
        );
        d2.turn_join_with_intent(
            w2,
            7,
            30,
            "Outlook",
            9,
            Intent::from_raw(Some("quick check"), Some(10)),
            11_000,
        );
        assert_eq!(d2.turn_next(w2, 11_000), Next::To(9, Why::Free));
        d2.turn_moved(w2, 9, Why::Free, None, 11_000);
        assert!(
            d2.turns
                .slot(w2)
                .unwrap()
                .away
                .as_ref()
                .unwrap()
                .short_visit
        );
        d2.turns.set_turn(9, w2, 30, "Outlook", Turn::Done);
        assert_eq!(d2.turn_next(w2, 11_500), Next::Back(7, Why::Done));
    }

    #[test]
    fn unclaimed_matured_promise_clears_when_holder_resumes_input_without_waiters() {
        let mut d = sessions();
        let w = 45;
        d.turns.set_turn_with(
            7,
            w,
            30,
            "Outlook",
            Turn::Free,
            Promise {
                in_seconds: Some(10),
                at_step_end: false,
            },
            Some("batch"),
            1_000,
        );
        // Promise matures at 11_000 ms with nobody waiting; holder starts fresh input at 20_000 ms.
        d.turns.call_start(7, Some(w), Call::Input, 20_000);
        d.turns.call_end(7, Some(w), Call::Input, 20_100);
        let slot = d.turns.slot(w).unwrap();
        assert_eq!(slot.yield_at_ms, None);
        assert!(!slot.at_step_end);
        // A long waiter arriving later at 21_000 ms must NOT immediately steal
        // the window with `why: free` from the stale unclaimed promise.
        d.turn_join_with_intent(
            w,
            7,
            30,
            "Outlook",
            8,
            Intent::from_raw(Some("later task"), Some(120)),
            21_000,
        );
        assert_eq!(d.turn_next(w, 21_000), Next::Stay);

        // Overlapping input calls while `at_step_end` is armed must NOT clear
        // `at_step_end` before the in-flight input finishes.
        let mut d2 = sessions();
        let w2 = 48;
        d2.turns.call_start(7, Some(w2), Call::Input, 1_000);
        d2.turns.set_turn_with(
            7,
            w2,
            30,
            "WeCom",
            Turn::Free,
            Promise {
                in_seconds: None,
                at_step_end: true,
            },
            None,
            1_050,
        );
        d2.turns.call_start(7, Some(w2), Call::Input, 1_100);
        d2.turn_join_with_intent(
            w2,
            7,
            30,
            "WeCom",
            8,
            Intent::from_raw(Some("long task"), Some(120)),
            1_150,
        );
        assert_eq!(d2.turn_next(w2, 1_150), Next::Stay);
        d2.turns.call_end(7, Some(w2), Call::Input, 1_200);
        assert_eq!(d2.turn_next(w2, 1_200), Next::Stay);
        d2.turns.call_end(7, Some(w2), Call::Input, 1_300);
        assert_eq!(d2.turn_next(w2, 1_300), Next::To(8, Why::Free));
    }

    #[test]
    fn short_visit_promoted_during_normal_visit_returns_to_home_before_long_waiter() {
        let mut d = sessions();
        // `sessions()` has live displays 7 (A), 8 (B), 9 (C); add 10 (long waiter D).
        d.add(
            10,
            "Display 10".into(),
            (1280.0, 800.0),
            Some(owner("s4", "Cursor", "Long", 4)),
            (),
        );
        let w = 77;
        // Normal visit: A (7) frees the window and B (8, long waiter) takes it.
        d.turns.set_turn(7, w, 30, "Outlook", Turn::Free);
        d.turn_join_with_intent(
            w,
            7,
            30,
            "Outlook",
            8,
            Intent::from_raw(Some("batch export"), Some(90)),
            1_050,
        );
        assert_eq!(d.turn_next(w, 1_050), Next::To(8, Why::Free));
        d.turn_moved(w, 8, Why::Free, None, 1_100);
        assert!(!d.turns.slot(w).unwrap().away.as_ref().unwrap().short_visit);

        // While B holds A's window, long waiter D (10) joins first, then short waiter C (9).
        d.turn_join_with_intent(
            w,
            8,
            30,
            "Outlook",
            10,
            Intent::from_raw(Some("long sync"), Some(120)),
            2_000,
        );
        d.turn_join_with_intent(
            w,
            8,
            30,
            "Outlook",
            9,
            Intent::from_raw(Some("quick check"), Some(10)),
            2_100,
        );

        // `next_waiter` (used by Peek) picks short waiter C before 60 s starvation,
        // and switches to long waiter D once D has waited 60 s.
        let slot = d.turns.slot(w).unwrap();
        assert_eq!(d.next_waiter(slot, 2_200).map(|w| w.display), Some(9));
        assert_eq!(d.next_waiter(slot, 62_000).map(|w| w.display), Some(10));

        // B finishes (`free`): short waiter C jumps ahead of long waiter D.
        d.turns.set_turn(8, w, 30, "Outlook", Turn::Free);
        assert_eq!(d.turn_next(w, 3_000), Next::To(9, Why::Free));
        d.turn_moved(w, 9, Why::Free, None, 3_100);
        assert!(
            d.turns.slot(w).unwrap().away.as_ref().unwrap().short_visit,
            "short waiter promoted during a normal visit must mark the active away slot short_visit"
        );

        // When C finishes (`done`), the window returns to A (7), NOT long waiter D (10).
        d.turns.set_turn(9, w, 30, "Outlook", Turn::Done);
        assert_eq!(d.turn_next(w, 4_000), Next::Back(7, Why::Done));

        // Even with NO calls in flight, holder's `turns.want` and `next_waiter`
        // (Peek) agree on short-visit ordering and the 60 s starvation floor.
        let mut d2 = sessions();
        let w2 = 78;
        let _ = d2.turn_join_with_intent(
            w2,
            7,
            30,
            "Outlook",
            8,
            Intent::from_raw(Some("long export"), Some(120)),
            1_000,
        );
        let _ = d2.turn_join_with_intent(
            w2,
            7,
            30,
            "Outlook",
            9,
            Intent::from_raw(Some("quick check"), Some(10)),
            1_500,
        );
        d2.turns.leave_call(w2, 8, 1_100);
        d2.turns.leave_call(w2, 9, 1_600);
        let slot2 = d2.turns.slot(w2).unwrap();
        assert_eq!(d2.next_waiter(slot2, 2_000).map(|w| w.display), Some(9));
        let holder2 = d2.turn_entries(7, Some(w2), 2_000);
        assert_eq!(
            holder2[0].want.as_ref().and_then(|x| x.purpose.as_deref()),
            Some("quick check")
        );
        let slot2_starved = d2.turns.slot(w2).unwrap();
        assert_eq!(
            d2.next_waiter(slot2_starved, 62_000).map(|w| w.display),
            Some(8)
        );
        let holder2_starved = d2.turn_entries(7, Some(w2), 62_000);
        assert_eq!(
            holder2_starved[0]
                .want
                .as_ref()
                .and_then(|x| x.purpose.as_deref()),
            Some("long export")
        );
    }

    #[test]
    fn incoming_transfer_and_target_input_are_mutually_exclusive() {
        let mut d = sessions();
        let w = 88;
        let t = WindowTarget {
            window_id: w,
            pid: 30,
        };
        d.get_mut(7).unwrap().claim(t, Origin::Launched, None);
        d.turns.set_turn(7, w, 30, "Outlook", Turn::Free);
        d.turn_join_with_intent(w, 7, 30, "Outlook", 8, Intent::default(), 1_000);
        let due = Next::To(8, Why::Free);
        assert_eq!(d.turn_next(w, 1_000), due);

        // While receiving display 8 runs a display-wide input call (e.g. queued
        // front replay), an incoming Window Turn onto 8 must be deferred.
        d.turns.call_start(8, None, Call::Input, 1_050);
        assert!(d.turn_still_due(w, 7, Some(due), 1_050).is_err());
        d.turns.call_end(8, None, Call::Input, 1_100);
        assert!(d.turn_still_due(w, 7, Some(due), 1_100).is_ok());

        // Once a transfer from 7 -> 8 is in flight, `moving_involving` flags
        // BOTH source 7 and destination 8 until the move completes or stops,
        // and per-display `move_epoch` advances on 7 and 8 without disturbing
        // unrelated display 9.
        let epoch7_0 = d.turns.move_epoch(7);
        let epoch8_0 = d.turns.move_epoch(8);
        let epoch9_0 = d.turns.move_epoch(9);
        let moved = d.turn_transfer(7, 8, t, "Outlook", 1_100).unwrap();
        let epoch7_1 = d.turns.move_epoch(7);
        let epoch8_1 = d.turns.move_epoch(8);
        assert!(epoch7_1 > epoch7_0);
        assert!(epoch8_1 > epoch8_0);
        assert_eq!(d.turns.move_epoch(9), epoch9_0);
        assert!(d.turns.moving_involving(7));
        assert!(d.turns.moving_involving(8));
        assert!(!d.turns.moving_involving(9));
        d.turns.stop_moving(w, moved.move_token.unwrap());
        assert!(!d.turns.moving_involving(7));
        assert!(!d.turns.moving_involving(8));
        d.turn_moved(w, 8, Why::Free, None, 1_150);
        assert!(d.turns.move_epoch(7) > epoch7_1);
        assert!(d.turns.move_epoch(8) > epoch8_1);
        assert_eq!(d.turns.move_epoch(9), epoch9_0);
    }

    #[test]
    fn ending_destination_during_inflight_visit_keeps_window_on_turn() {
        let mut d = sessions();
        let w = 91;
        let t = WindowTarget {
            window_id: w,
            pid: 30,
        };
        d.get_mut(7).unwrap().claim(t, Origin::HandedOver, None);
        d.turns.set_turn(7, w, 30, "WeCom", Turn::Free);
        d.turn_join_with_intent(w, 7, 30, "WeCom", 8, Intent::default(), 1_000);
        let moved = d.turn_transfer(7, 8, t, "WeCom", 1_100).unwrap();

        // While the visit transfer 7 -> 8 is settling, ending display 8 must
        // treat `w` as turn-leaving so `return_handovers` does not send it home
        // or erase its visit return obligation.
        assert!(d.turn_leaving(8).contains(&w));
        assert!(d.turn_waits_on(8));

        // Once `turn_moved_if` commits the landed visit onto ended display 8,
        // `turn_next` immediately schedules its return back to display 7.
        d.finish_transfer(&moved);
        let _ = d.end(8, crate::model::EndReason::Finished);
        d.turns.display_ended(8);
        assert!(d.turn_moved_if(
            w,
            8,
            Why::Free,
            None,
            1_200,
            moved.move_token,
            Some(moved.from_lifetime),
        ));
        assert_eq!(d.turn_next(w, 1_200), Next::Back(7, Why::End));
        assert!(d.turn_leaving(8).contains(&w));
        assert!(d.turn_waits_on(8));
    }

    #[test]
    fn ending_destination_during_inflight_short_visit_preserves_return_priority() {
        let mut d = sessions();
        let w = 92;
        let t = WindowTarget {
            window_id: w,
            pid: 30,
        };
        d.get_mut(7).unwrap().claim(t, Origin::HandedOver, None);
        d.turns.set_turn(7, w, 30, "WeCom", Turn::Free);
        // Display 8 is a short-visit waiter; display 9 is a long waiter queued too.
        d.turn_join_with_intent(
            w,
            7,
            30,
            "WeCom",
            8,
            Intent {
                purpose: Some("quick check".into()),
                expect_secs: Some(10),
            },
            1_000,
        );
        d.turn_join_with_intent(
            w,
            7,
            30,
            "WeCom",
            9,
            Intent {
                purpose: Some("long work".into()),
                expect_secs: Some(120),
            },
            1_010,
        );
        // Selected as Why::Free (not Why::ShortVisit), then display 8 ends while
        // the transfer is settling (removing 8 from `slot.waiters`).
        let moved = d.turn_transfer(7, 8, t, "WeCom", 1_100).unwrap();
        d.finish_transfer(&moved);
        let _ = d.end(8, crate::model::EndReason::Finished);
        d.turns.display_ended(8);
        assert!(d.turn_moved_if(
            w,
            8,
            Why::Free,
            None,
            1_200,
            moved.move_token,
            Some(moved.from_lifetime),
        ));
        // Must preserve short-visit priority and return to source 7 rather than
        // handing the window straight to long waiter 9.
        assert_eq!(d.turn_next(w, 1_200), Next::Back(7, Why::End));
    }
}
