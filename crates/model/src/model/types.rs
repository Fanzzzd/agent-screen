use super::{DisplayId, Rect, WindowId};
use crate::access::Authority;
#[cfg(not(test))]
use crate::prelude::*;
use serde::{Deserialize, Serialize};

/// A display's role in window ownership. A test stage may supply the User
/// role without changing the hardware's identity or the placement rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayRole {
    User,
    Agent,
    Closet,
}

impl DisplayRole {
    pub fn from_hardware(vendor: u32, model: u32, simulated_user: bool) -> Self {
        match crate::inventory::hardware_role(vendor, || model) {
            Self::Agent if simulated_user => Self::User,
            role => role,
        }
    }

    /// Only a user's window can be offered in a Window Request.
    pub fn accepts_window_request(self) -> bool {
        self == Self::User
    }
}

/// One app window, by owner process and window id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct WindowTarget {
    pub pid: i32,
    pub window_id: WindowId,
}

/// The Agent Session an Agent Display belongs to.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Owner {
    /// Stable per client session: Claude Code's session ID, Codex's
    /// `session_id`, or the MCP process as a fallback.
    pub session_key: String,
    /// "Claude Code", "Codex", or whatever the client reports.
    pub client: String,
    /// Task title the agent gave, or the project folder name.
    pub title: String,
    /// The control connection that created the display. When it closes, the
    /// display stops taking input (ADR 0004).
    #[serde(skip)]
    pub connection: u64,
}

impl Owner {
    /// "Claude Code · Book flights".
    pub fn label(&self) -> String {
        format!("{} · {}", self.client, self.title)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum EndReason {
    /// The agent called `end_display`.
    Finished,
    /// Its control connection closed.
    Disconnected,
    /// The user closed it while the agent was using it.
    ClosedByUser,
}

impl EndReason {
    /// Whether the display's Handovers go back to the user as it ends.
    /// When the Agent Session stops, by `end_display` or a closed
    /// connection, they go at once: the user's window must not wait on a
    /// Review Display they may never open, where the same session can't
    /// take it again either (#161). When the user closes the display, the
    /// dismissal plan returns them.
    pub fn returns_handovers(self) -> bool {
        self != Self::ClosedByUser
    }
}

/// How a window came onto an Agent Display. Decides what dismissal does with
/// it when the agent left no Disposition.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Origin {
    /// Opened by the Agent Session: through `launch_app`, or by an action in
    /// one of its apps, such as New Document.
    Launched,
    /// An existing window the Agent Session placed.
    Placed,
    /// A Handover from the user.
    HandedOver,
    /// Already on the display when the agent gave it a Disposition.
    Found,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Launched => "launched",
            Self::Placed => "placed",
            Self::HandedOver => "handedOver",
            Self::Found => "found",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Keep,
    Close,
}

impl Disposition {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "keep" => Some(Self::Keep),
            "close" => Some(Self::Close),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Close => "close",
        }
    }
}

/// Where a handed-over window lived before, so it can go back there.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Home {
    /// The display at Handover, if the frame identified one unambiguously.
    pub display: Option<crate::stranding::HomeDisplay>,
    /// Global frame, top-left origin.
    pub frame: Rect,
    /// The `AeroSpace` workspace, when `AeroSpace` manages the window.
    pub workspace: Option<String>,
    /// The user had it minimized to the Dock: it goes back there (#221).
    pub minimized: bool,
    /// The macOS Space it was on when it came from another one, not the
    /// display's (#413): it goes back to that Space with its frame.
    pub space: Option<u64>,
}

impl Home {
    pub fn placement(&self) -> crate::stranding::Placement {
        crate::stranding::Placement::Restore {
            frame: self.frame,
            display: self.display,
        }
    }

    /// The home of a window brought out of the Dock, at `frame`, its frame
    /// there: back in the Dock, whatever Accessibility said of it before.
    pub fn from_dock(frame: Rect) -> Self {
        Self {
            display: None,
            frame,
            workspace: None,
            minimized: true,
            space: None,
        }
    }

    /// The macOS Space the window goes back to on its way home, once its
    /// frame is back: the one it came from, while that is still one of the
    /// user's desktops (`user_spaces`). None for a window `AeroSpace` files in
    /// a workspace, which `AeroSpace` places, and for one going back to the
    /// Dock.
    pub fn space_to_restore(&self, user_spaces: &[u64]) -> Option<u64> {
        let space = self.space?;
        (self.workspace.is_none() && !self.minimized && user_spaces.contains(&space))
            .then_some(space)
    }
}

/// What a take-back changed on a display, for [`super::Display::give_back_failed`]
/// when the window couldn't leave it.
#[derive(Clone, PartialEq, Debug)]
pub struct GivenBack {
    pub target: WindowTarget,
    /// The window's record before, with its home.
    pub record: Option<Record>,
    pub(super) was_returned: bool,
    pub(super) serial: u64,
    /// Its place on the Transit Display, when it left that (ADR 0031).
    pub(super) transit: Option<crate::transit::InTransit>,
}

impl GivenBack {
    pub fn home(&self) -> Option<Home> {
        self.record.as_ref().and_then(|r| r.home.clone())
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Record {
    pub target: WindowTarget,
    pub origin: Origin,
    pub disposition: Option<Disposition>,
    pub home: Option<Home>,
    /// A regather saw the window leave this display on its own, moved by
    /// its app or the user and not by a display change. It is a stray, and
    /// later regathers leave it where it is until it is home or placed here
    /// again (`regather`).
    pub left: bool,
    /// The hidden window this display started has no confirmed placement.
    /// `list_windows` exposes it for recovery.
    pub pending_recovery: bool,
    /// Agent Screen saw the session open this window
    /// (`Displays::prove_opened`), or the user agreed to hand it over
    /// (`Displays::hand_over`, `Displays::prove_given`). A window's app, its
    /// place, a move, a recovery and an Origin prove nothing. Gone for good
    /// once the window turns out to be the user's.
    #[serde(default)]
    pub proven: bool,
}

/// Where the Agent Session last pointed or clicked, in display points.
/// `seq` grows with every action, so a view can tell a new click from one it
/// already animated.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct AgentPointer {
    pub x: f64,
    pub y: f64,
    pub click: bool,
    pub seq: u64,
}

/// A hand-over claimed and not yet moved: what authorized it, and the
/// grant's revoke count then.
#[derive(Clone, PartialEq, Debug)]
pub struct Ticket {
    pub(super) serial: u64,
    pub target: WindowTarget,
    pub authority: Authority,
    pub revokes: u64,
    /// The record the claim replaced.
    pub before: Option<Record>,
    /// The user had taken the window back before.
    pub was_returned: bool,
}

/// A window `place_window` moved from one of a session's displays to
/// another, with what `Displays::undo_move` puts back if it didn't arrive.
#[derive(Clone, PartialEq, Debug)]
pub struct Moved {
    pub from: DisplayId,
    pub to: DisplayId,
    pub(super) from_lifetime: u64,
    pub(super) to_lifetime: u64,
    /// Source display's per-window record serial left by `move_between`
    /// (after forgetting `window` on `from`), so rollback never clobbers a
    /// newer record or Hand Over on `from` (#413).
    pub(super) from_serial: u64,
    /// Destination display's per-window record serial assigned by `move_between`,
    /// so rollback never clobbers a newer Hand Over or placement (#413).
    pub to_serial: u64,
    pub target: WindowTarget,
    /// The source display's record of the window, if it had one.
    pub(super) record: Option<Record>,
    /// The destination's record before, if it had one.
    pub(super) before_to: Option<Record>,
    /// The placement's token (`Turns::placing_within`): no window lookup
    /// starts until `Displays::placed` or `Displays::undo_move` (#501).
    pub(super) placing: u64,
}

/// Which display a call began on: a handle can be reused by a later one, of
/// either kind.
pub type Lifetime = (DisplayKind, u64);

/// What a display handle addresses: a virtual Agent Display created by
/// Agent Screen, a physical User Display attached through `use_display`,
/// or a connected Phone Screen attached through `use_display` with
/// `phone` (ADR 0033). Phones live in their own registry
/// (`phone::Phones`), never in `Displays`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayKind {
    #[default]
    Virtual,
    User,
    Phone,
}

impl DisplayKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Virtual => "virtual",
            Self::User => "user",
            Self::Phone => "phone",
        }
    }

    pub fn from_str_tag(tag: &str) -> Option<Self> {
        match tag {
            "virtual" => Some(Self::Virtual),
            "user" => Some(Self::User),
            "phone" => Some(Self::Phone),
            _ => None,
        }
    }
}

// MARK: Dismissal defaults

/// What happens to one window when the user dismisses its display.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fate {
    GiveBack,
    Close,
}

/// The default for one window. `origin` is None for a window Agent Screen
/// never tracked.
pub fn default_fate(
    origin: Option<Origin>,
    disposition: Option<Disposition>,
    of_launched_app: bool,
) -> Fate {
    match (origin, disposition) {
        (Some(Origin::HandedOver), _) => Fate::GiveBack,
        (_, Some(Disposition::Keep)) => Fate::GiveBack,
        (_, Some(Disposition::Close)) => Fate::Close,
        (Some(Origin::Launched), None) => Fate::Close,
        (Some(Origin::Placed | Origin::Found), None) => Fate::GiveBack,
        // A further window of an app the agent launched is the agent's;
        // anything else may be the user's.
        (None, None) => {
            if of_launched_app {
                Fate::Close
            } else {
                Fate::GiveBack
            }
        }
    }
}
