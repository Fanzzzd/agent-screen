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
//! it for good ([`Avail::Keep`]). [`crate::model::Displays::turn_next`] picks where the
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

use crate::model::{DisplayId, Record, WindowId};
use crate::session::Liveness;
use serde_json::Value;

mod displays;
mod entries;
mod turns;
mod wait;

pub use turns::{Saved, Turns, avail, avail_with_promise};
pub use wait::{DELIVERY_GRACE_MS, Look, Wait};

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
    /// When its call's `timeout_seconds` for waiting in line runs out: no
    /// move to it starts after that ([`Turns::set_call_until`]).
    pub until_ms: Option<u64>,
    /// A rollback took its running call out of the line: no move to it
    /// starts, but its place stays until the call returns.
    pub withdrawn: bool,
}

impl Waiter {
    /// Its call returned more than [`PLACE_MS`] ago: the place is gone,
    /// even before [`Turns::prune`] runs, and a new call is a new arrival
    /// (ADR 0030, #481).
    pub fn expired(&self, now_ms: u64) -> bool {
        !self.in_flight && now_ms.saturating_sub(self.last_call_ms) > PLACE_MS
    }

    /// Its call runs and still waits in line at `now_ms`: a move to it may
    /// start. A call past its timeout only waits for a move already running.
    pub fn calling(&self, now_ms: u64) -> bool {
        self.in_flight && !self.withdrawn && self.until_ms.is_none_or(|until| now_ms < until)
    }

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
    /// The call token of the destination's `place_window` call, when that
    /// call still waited in line as the move started: only that call waits
    /// for the move past its timeout.
    moving_call: Option<u64>,
    /// The call the last committed move answered, until the next move
    /// starts: an older call of the same display did not get the window.
    arrived_call: Option<u64>,
    /// Monotonic token for the active move so stale transfer cleanup cannot
    /// clear a newer turn slot's `moving` flag after Take Back.
    move_token: Option<u64>,
    /// How many moves of this slot started, so a lookup can tell whether
    /// this window moved while it ran ([`Turns::look_start`]).
    moves: u64,
    /// After a restart, the session key of the session it goes back to,
    /// until that session has a live display again.
    pub from_key: Option<String>,
}

impl Slot {
    /// The call the running move started for, if it still waited in line.
    pub fn moving_call(&self) -> Option<u64> {
        self.moving_call
    }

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
            moving_call: None,
            arrived_call: None,
            move_token: None,
            moves: 0,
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

#[cfg(test)]
mod tests;
