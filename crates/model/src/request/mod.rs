//! Help, Control and Window Requests: what an Agent Session asks the user
//! on its display, how each one ends, and what the waiting agent hears.
//!
//! Each display keeps its open requests in [`Requests`], at most one of
//! each kind. A request ends only through [`Requests::resolve`], with a
//! [`Resolution`] that carries what the user gave: their words, a window.
//! The request's own waiter hears it (a Window Request's `place_window`), and
//! the agent's waits for the user ([`crate::model::Displays::wait_for_control`]) wake with
//! a [`Woken`]. The transitions below are `Displays` methods, since a Help
//! or Control Request hangs on the display's Takeover; those that need the
//! platform return [`Effect`]s, which the app applies once (ADR 0004,
//! ADR 0015).

use crate::held::Held;
#[cfg(not(test))]
use crate::prelude::*;

use crate::model::{DisplayId, WindowTarget};

use futures_channel::oneshot;
use serde_json::{Value, json};

pub type RequestId = u64;

/// The longest reply the user can send an agent, in characters.
pub const REPLY_CHARS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Help,
    Control,
    Window,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Help => "help",
            Self::Control => "control",
            Self::Window => "window",
        }
    }
}

/// A window by its owner and the names the user knows it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedWindow {
    pub target: WindowTarget,
    pub app: String,
    pub title: String,
}

/// What the agent asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Step in, with a reason and up to five steps. `answers`: the asker's
    /// MCP server understands answers other than a Takeover, so the user
    /// is offered Continue, Reply and Give a Window (ADR 0015). One built
    /// earlier reads every answer as "You have control".
    Help {
        reason: String,
        steps: Vec<String>,
        answers: bool,
    },
    /// During a Takeover, hand the display back. `left`: Agent Screen
    /// asks itself, as the user left the Viewer (ADR 0027), and the card
    /// says so in their language; `reason` is then empty.
    Control { reason: String, left: bool },
    /// One of the user's windows, one the agent didn't start (ADR 0007),
    /// or one another Agent Session holds, which `held` names (ADR 0017).
    Window {
        window: NamedWindow,
        held: Option<Held>,
    },
}

impl Ask {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Help { .. } => Kind::Help,
            Self::Control { .. } => Kind::Control,
            Self::Window { .. } => Kind::Window,
        }
    }
}

#[derive(Debug)]
pub struct Request {
    pub id: RequestId,
    pub ask: Ask,
    /// The user put it off with Later. The card steps aside for it; the
    /// menu bar icon and the notification still show it. A new request
    /// has a new id and is not put off, even with the same reason.
    pub put_off: bool,
    /// A Window Request's `place_window` call, waiting for the answer.
    answer: Option<oneshot::Sender<Resolution>>,
}

impl Request {
    pub fn kind(&self) -> Kind {
        self.ask.kind()
    }
}

/// How a request ended, with what the user gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Help: the user took the display over and handed it back.
    TookOver,
    /// Control is the agent's: the user handed the display back, as Let …
    /// Continue does for a Control Request, or it was never theirs.
    HandedBack,
    /// Help: the user let the agent go on without taking over.
    Continue,
    /// Help: the user handed this window over to the display. Window: the
    /// user's Hand Over.
    HandedOver(NamedWindow),
    /// Help: the user's reply, as typed.
    Instructions(String),
    /// Control: Keep Control; the Takeover goes on.
    Kept,
    /// Window: Keep; the window stays the user's.
    Declined,
    /// Window: the user's Hand Over for a window of theirs that another
    /// Agent Session took while the card was open. Nothing moved; the
    /// asker asks again, naming that session (ADR 0017).
    Claimed,
    /// The agent took it back.
    Withdrawn,
    /// The agent asked again, and the new request stands in for it.
    Replaced,
    /// Window: no answer in time.
    TimedOut,
    /// The display ended.
    Ended,
}

impl Resolution {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TookOver => "tookOver",
            Self::HandedBack => "handedBack",
            Self::Continue => "continue",
            Self::HandedOver(_) => "handedOver",
            Self::Instructions(_) => "instructions",
            Self::Kept => "kept",
            Self::Declined => "declined",
            Self::Claimed => "claimed",
            Self::Withdrawn => "withdrawn",
            Self::Replaced => "replaced",
            Self::TimedOut => "timedOut",
            Self::Ended => "ended",
        }
    }
}

/// What a wait for the user ends with: the request that ended, if one did,
/// and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Woken {
    pub request: Option<Kind>,
    pub resolution: Resolution,
    /// `TookOver` only: the user's Reply or Give that the agent hadn't heard
    /// when the Takeover superseded it. Their words or window still reach
    /// the agent with the hand-back.
    pub superseded: Option<Resolution>,
}

impl Woken {
    pub fn of(request: Option<Kind>, resolution: Resolution) -> Self {
        Self {
            request,
            resolution,
            superseded: None,
        }
    }

    /// The hand-back after a Takeover that superseded an answer nobody
    /// heard: a Reply's words or a Give's window go along, as the agent
    /// would otherwise never get them. A Continue carries nothing.
    fn took_over(unheard: Option<Self>) -> Self {
        let superseded = unheard
            .map(|w| w.resolution)
            .filter(|r| matches!(r, Resolution::Instructions(_) | Resolution::HandedOver(_)));
        Self {
            superseded,
            ..Self::of(Some(Kind::Help), Resolution::TookOver)
        }
    }

    /// The control socket's account of it (ADR 0005): `resolution`,
    /// `request`, and the user's `text` or `window`. `closed_by_user` marks
    /// an end the user chose. `outcome` is the reply's older field, for an
    /// MCP server built before resolutions.
    pub fn to_json(&self, closed_by_user: bool) -> Value {
        let ended = self.resolution == Resolution::Ended;
        let resolution = if ended && closed_by_user {
            "closedByUser"
        } else {
            self.resolution.as_str()
        };
        let outcome = match &self.resolution {
            Resolution::TimedOut => "timedOut",
            Resolution::Kept => "kept",
            Resolution::Ended if closed_by_user => "closedByUser",
            Resolution::Ended => "ended",
            _ => "returned",
        };
        let mut out = json!({
            "resolution": resolution,
            "request": self.request.map(Kind::as_str),
            "outcome": outcome,
        });
        if let Some(superseded) = &self.superseded {
            out["superseded"] = json!(superseded.as_str());
        }
        match self.superseded.as_ref().unwrap_or(&self.resolution) {
            Resolution::Instructions(text) => out["text"] = json!(text),
            Resolution::HandedOver(window) => {
                out["window"] = json!({
                    "windowId": window.target.window_id,
                    "app": window.app,
                    "title": window.title,
                });
            }
            _ => {}
        }
        out
    }
}

/// What the platform must do after a transition, applied once by the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The user took the display over, or handed it back: the agent's
    /// input stops or resumes, and the Input Queue hears it.
    Takeover { display: DisplayId, on: bool },
    /// The user's Hand Over: move the window onto the display as a
    /// Handover.
    HandOver {
        display: DisplayId,
        target: WindowTarget,
    },
}

/// The user's answer, from the card, a notification or the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Help: let the agent go on without taking over. Control: Let …
    /// Continue, which hands the display back.
    Continue,
    /// Help: the user's words for the agent.
    Reply(String),
    /// Window: Hand Over.
    Give,
    /// Window: Keep.
    Keep,
    /// Control: Keep Control, timed against native input still in flight.
    KeepControl(crate::host::Instant),
}

/// Why an answer changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unanswered {
    /// No request of that kind is open on a live display, or the open one
    /// isn't the one the user answered: the agent asked again since.
    NotOpen,
    /// The answer doesn't fit the request: Keep for a Help Request, an
    /// empty or too long reply, or Continue for an asker that only
    /// understands a Takeover.
    Unfit,
    /// The user is in control: the hand-back answers the Help Request.
    InTakeover,
}

impl Unanswered {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotOpen => "no such request is open on this display",
            Self::Unfit => "that answer doesn't fit the request",
            Self::InTakeover => {
                "the user is in control of the display; the hand-back answers its Help Request"
            }
        }
    }
}

/// What asking for control did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ControlAsk {
    /// A new Control Request is open.
    Asked,
    /// One was open already; it stands as it was.
    AlreadyAsked,
    /// The agent has control, or the display isn't live.
    NotNeeded,
}

/// What asking for help did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelpAsked {
    /// A new Help Request is open.
    Opened(RequestId),
    /// The user had answered the agent's last Help Request after its wait
    /// ended. The agent hears that answer and the user isn't asked again.
    Answered(Woken),
}

/// What `wait_for_control` gets right away, or a receiver to await.
pub enum Wait {
    Now(Woken),
    Later(oneshot::Receiver<Woken>),
}

/// A display's open requests and the agent's waits for the user.
#[derive(Debug, Default)]
pub struct Requests {
    last_id: RequestId,
    open: Vec<Request>,
    waiters: Vec<oneshot::Sender<Woken>>,
    /// A Help Request's answer no wait was there to hear: the agent's
    /// `request_help` had timed out, or the user answered between its two
    /// socket calls. The next wait or Help Request outside a Takeover gets
    /// it.
    unheard: Option<Woken>,
}

impl Requests {
    pub fn get(&self, kind: Kind) -> Option<&Request> {
        self.open.iter().find(|r| r.kind() == kind)
    }

    pub fn is_open(&self, kind: Kind) -> bool {
        self.get(kind).is_some()
    }

    pub fn any_open(&self) -> bool {
        !self.open.is_empty()
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    /// The open Help Request's reason and steps.
    pub fn help(&self) -> Option<(&str, &[String])> {
        match &self.get(Kind::Help)?.ask {
            Ask::Help { reason, steps, .. } => Some((reason, steps)),
            _ => None,
        }
    }

    /// Whether the open Help Request's asker understands answers other
    /// than a Takeover: only then does the user see Continue, Reply and
    /// Give a Window.
    pub fn help_answers(&self) -> bool {
        matches!(
            self.get(Kind::Help).map(|r| &r.ask),
            Some(Ask::Help { answers: true, .. })
        )
    }

    /// The open Control Request's reason, and whether Agent Screen asks
    /// because the user left the Viewer.
    pub fn control(&self) -> Option<(&str, bool)> {
        match &self.get(Kind::Control)?.ask {
            Ask::Control { reason, left } => Some((reason, *left)),
            _ => None,
        }
    }

    /// Whether the agent itself has a Control Request open, not the card
    /// Agent Screen shows because the user left the Viewer.
    pub fn agent_asked_control(&self) -> bool {
        matches!(self.control(), Some((_, false)))
    }

    pub fn window(&self) -> Option<&NamedWindow> {
        match &self.get(Kind::Window)?.ask {
            Ask::Window { window, .. } => Some(window),
            _ => None,
        }
    }

    /// Who holds the window the open Window Request asks for, when another
    /// Agent Session or a Review Display does (ADR 0017).
    pub fn window_held(&self) -> Option<&Held> {
        match &self.get(Kind::Window)?.ask {
            Ask::Window { held, .. } => held.as_ref(),
            _ => None,
        }
    }

    /// The request the card asks about on this display: a Window Request
    /// first, then a Control Request, then a Help Request outside a
    /// Takeover. During a Takeover the user is already at the display, and
    /// handing it back answers the Help Request, so only the card steps
    /// aside: the menu bar icon and the notification show every open
    /// request, as `Display::open_request` gives them.
    pub fn on_card(&self, takeover: bool) -> Option<&Request> {
        self.get(Kind::Window)
            .or_else(|| self.get(Kind::Control))
            .or_else(|| self.get(Kind::Help).filter(|_| !takeover))
    }

    /// Open a request, replacing one of its kind, which ends as Replaced.
    pub(crate) fn open(
        &mut self,
        ask: Ask,
        answer: Option<oneshot::Sender<Resolution>>,
    ) -> RequestId {
        let kind = ask.kind();
        self.resolve(kind, Resolution::Replaced);
        self.last_id += 1;
        self.open.push(Request {
            id: self.last_id,
            ask,
            put_off: false,
            answer,
        });
        self.last_id
    }

    /// The one way a request ends: it leaves the open requests and its own
    /// waiter hears how. Waits for the user wake separately, by `wake`,
    /// as only some ends free the agent.
    pub fn resolve(&mut self, kind: Kind, resolution: Resolution) -> Option<Request> {
        let index = self.open.iter().position(|r| r.kind() == kind)?;
        let mut request = self.open.remove(index);
        if let Some(answer) = request.answer.take() {
            // An error means the caller stopped waiting, so nobody needs the answer.
            answer.send(resolution).ok();
        }
        Some(request)
    }

    /// Wake every wait for the user. A Help Request's answer that no wait
    /// hears is kept for the next one; one a wait hears makes an older
    /// unheard answer past.
    fn wake(&mut self, woken: Woken) {
        let mut heard = false;
        for waiter in self.waiters.drain(..) {
            heard |= waiter.send(woken.clone()).is_ok();
        }
        let answer = woken.request == Some(Kind::Help)
            && !matches!(
                woken.resolution,
                Resolution::Withdrawn | Resolution::Replaced | Resolution::Ended
            );
        if answer {
            self.unheard = (!heard).then_some(woken);
        }
    }

    /// Every request ends with the display, and every wait hears it.
    pub(crate) fn end(&mut self) {
        for kind in [Kind::Help, Kind::Control, Kind::Window] {
            self.resolve(kind, Resolution::Ended);
        }
        self.unheard = None;
        self.wake(Woken::of(None, Resolution::Ended));
    }
}

/// A reply the user typed, exactly as typed, spaces and line breaks too;
/// None when it is blank or longer than `REPLY_CHARS` characters.
pub fn reply_text(text: &str) -> Option<String> {
    (!text.trim().is_empty() && text.chars().count() <= REPLY_CHARS).then(|| text.to_string())
}

mod displays;

#[cfg(test)]
mod tests;
