//! Window Turn: Agent Sessions take turns at a window, with no card
//! (ADR 0030).
//!
//! The session that has a window says what it needs of it with `turn` on a
//! call it makes anyway: [`Turn::Use`] (the default), [`Turn::Free`] (not
//! using it now, others may take it between its steps; it comes back) or
//! [`Turn::Done`] (finished with it). Its calls on the window count as use
//! ([`Usage`]). [`avail`] turns the two into what a session that asks with
//! `place_window` may do: wait ([`Avail::Busy`], [`Avail::User`]), take it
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
#[cfg(not(test))]
use crate::prelude::*;
use crate::session::Liveness;
use core::fmt::Write as _;
use serde_json::Value;

mod displays;
mod entries;
mod turns;
pub mod wait;

pub use turns::{Look, Saved, Turns, avail, avail_with_promise};

/// A holder with no call on a window for this long has stopped using it.
pub const IDLE_MS: u64 = 30_000;

/// A waiter's place outlives its `place_window` call by this long; repeating
/// the call keeps it.
pub const PLACE_MS: u64 = 120_000;

/// `place_window`'s wait in line when the call gives no `timeout_seconds`.
pub const QUEUE_SECS: f64 = 120.0;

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
/// empty input, and cap at [`PURPOSE_MAX`] Unicode characters without leaving
/// a trailing space when truncation lands on a word boundary (#412).
pub fn clean_purpose(raw: &str) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(PURPOSE_MAX).collect();
    let trimmed = truncated.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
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
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "use" => Some(Self::Use),
            "free" => Some(Self::Free),
            "done" => Some(Self::Done),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Use => "use",
            Self::Free => "free",
            Self::Done => "done",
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
    /// Waits for it to change (`wait_for_change`).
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
    #[must_use]
    pub fn merged(&self, other: &Self) -> Self {
        let later = |a: Option<u64>, b: Option<u64>| a.max(b);
        Self {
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
    /// Its `place_window` call is running: only then does the window move to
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
    /// Its call returned more than [`PLACE_MS`] ago: the place is gone,
    /// even before [`Turns::prune`] runs, and a new call is a new arrival
    /// (ADR 0030, #481).
    pub fn expired(&self, now_ms: u64) -> bool {
        !self.in_flight && now_ms.saturating_sub(self.last_call_ms) > PLACE_MS
    }

    /// Whether this waiter qualifies for short-visit priority (`<= 30 s`, #412).
    pub fn is_short_visit(&self) -> bool {
        self.expect_secs
            .is_some_and(|s| s > 0 && s <= SHORT_VISIT_MAX_SECS)
    }
}

/// One window that has a turn, a visit or a line.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent state flags of one turn slot"
)]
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
    /// Moves of the window this slot has seen: Window Turn transfers and
    /// placements between one session's displays. A window lookup that
    /// spans a move can miss a window that was off screen for it (#501,
    /// #502).
    moves: u64,
    /// After a restart, the session key of the session it goes back to,
    /// until that session has a live display again.
    pub from_key: Option<String>,
    /// Running calls whose place another display of their session took, by
    /// call token, with that display (#500).
    replaced: Vec<(u64, DisplayId)>,
}

impl Slot {
    fn new(slot_id: u64, holder: DisplayId, pid: i32, app: &str) -> Self {
        Self {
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
            moves: 0,
            from_key: None,
            replaced: Vec::new(),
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
            Self::Got => "got",
            Self::Went => "went",
            Self::Back => "back",
            Self::Left => "left",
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
            Self::Idle => "idle",
            Self::Free => "free",
            Self::ShortVisit => "short_visit",
            Self::Done => "done",
            Self::End => "end",
            Self::User => "user",
        }
    }

    /// A visit: the window goes back after.
    fn visits(self) -> bool {
        matches!(self, Self::Idle | Self::Free | Self::ShortVisit)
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

/// Why a display has no say in a window's turn
/// ([`crate::model::Displays::turn_say`]): a `turn` it names for the
/// window would change nothing, so the call fails instead (#542).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoSay {
    /// Display `holder` has the window.
    Elsewhere { holder: DisplayId, whose: Whose },
    /// A move of the window runs, to display `to` when known: the display
    /// that has it is the one it lands on.
    Moving { to: Option<DisplayId> },
    /// No Agent Display has it.
    Nowhere,
}

/// Whose the display that has a window is, to the asking display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    /// Another display of the asking session.
    Ours,
    /// A live display of another Agent Session.
    Theirs,
    /// A display no live session uses: a Review Display, or one with no
    /// session.
    Nobodys,
}

impl NoSay {
    /// The error display `id`'s call naming window `w` answers.
    pub fn message(self, w: WindowId, id: DisplayId) -> String {
        match self {
            Self::Elsewhere {
                holder,
                whose: Whose::Ours,
            } => format!(
                "window {w} is on your display {holder}, not on display {id}, so nothing changed. Say its turn with display_id {holder}"
            ),
            Self::Elsewhere {
                holder,
                whose: Whose::Theirs,
            } => format!(
                "window {w} is on display {holder}, another agent session's, not on display {id}, so nothing changed. Only the display that has a window says its turn"
            ),
            Self::Elsewhere {
                holder,
                whose: Whose::Nobodys,
            } => format!(
                "window {w} is on display {holder}, not on display {id}, so nothing changed. Only the display that has a window says its turn"
            ),
            Self::Moving { to: Some(to) } if to == id => format!(
                "window {w} is moving to display {id} now, so nothing changed. Say its turn again once it has landed, in about 3 s"
            ),
            Self::Moving { to: Some(to) } => format!(
                "window {w} is moving to display {to} now, not to display {id}, so nothing changed. Only the display that has a window says its turn"
            ),
            Self::Moving { to: None } => format!(
                "window {w} is moving between displays now, so nothing changed. In about 3 s, call list_windows and say its turn on the display that has it"
            ),
            Self::Nowhere => format!(
                "no window with that id on display {id}, so nothing changed; call list_windows for its windows"
            ),
        }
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
            Self::Use => "use",
            Self::Free => "free",
            Self::Done => "done",
            Self::Away => "away",
            Self::Wait => "wait",
            Self::Held => "held",
            Self::Gone => "gone",
        }
    }

    fn of(turn: Turn) -> Self {
        match turn {
            Turn::Use => Self::Use,
            Turn::Free => Self::Free,
            Turn::Done => Self::Done,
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
            Self::Use => "use",
            Self::Idle => "idle",
            Self::Free => "free",
            Self::Done => "done",
            Self::User => "user",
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
        Self {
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
            write!(out, r#","n":{}"#, self.n).expect("writing to a String cannot fail");
        }
        if let Some(peer) = &self.peer {
            write!(out, r#","peer":{}"#, text(peer)).expect("writing to a String cannot fail");
        }
        if let Some(pst) = self.pst {
            write!(out, r#","pst":"{}""#, pst.as_str()).expect("writing to a String cannot fail");
        }
        if let Some(s) = self.s {
            write!(out, r#","s":{s}"#).expect("writing to a String cannot fail");
        }
        if let Some(purpose) = &self.purpose {
            write!(out, r#","purpose":{}"#, text(purpose))
                .expect("writing to a String cannot fail");
        }
        if let Some(eta) = self.eta {
            write!(out, r#","eta":{eta}"#).expect("writing to a String cannot fail");
        }
        if let Some(want) = &self.want {
            write!(out, r#","want":{{"peer":{}"#, text(&want.peer))
                .expect("writing to a String cannot fail");
            if let Some(purpose) = &want.purpose {
                write!(out, r#","purpose":{}"#, text(purpose))
                    .expect("writing to a String cannot fail");
            }
            if let Some(s) = want.s {
                write!(out, r#","s":{s}"#).expect("writing to a String cannot fail");
            }
            out.push('}');
        }
        if let Some(from) = &self.from {
            write!(out, r#","from":{}"#, text(from)).expect("writing to a String cannot fail");
        }
        if let Some(ev) = self.ev {
            write!(out, r#","ev":"{}""#, ev.as_str()).expect("writing to a String cannot fail");
        }
        if let Some(why) = self.why {
            write!(out, r#","why":"{}""#, why.as_str()).expect("writing to a String cannot fail");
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

/// Entries `later` read after `earlier`, into one list: a later entry for
/// a window replaces the earlier one, and keeps the earlier `ev` and `why`
/// when it has none, since a session hears a change once (#542).
pub fn merge(earlier: &mut Vec<Entry>, later: &[Entry]) {
    for entry in later {
        match earlier.iter_mut().find(|e| e.w == entry.w) {
            Some(old) => {
                let mut new = entry.clone();
                if new.ev.is_none() {
                    new.ev = old.ev;
                    new.why = old.why;
                }
                *old = new;
            }
            None => earlier.push(entry.clone()),
        }
    }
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
/// which `launch_app` gives before anyone asks.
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
