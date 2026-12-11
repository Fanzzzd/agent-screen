//! Agent Displays and what Agent Screen knows about them, independent of the
//! platform. The vocabulary follows CONTEXT.md.
//!
//! `H` is the platform's handle that keeps a display alive. Tests use `()`.

use crate::access::{Access, Authority, Refusal};
use crate::ended::Endings;
pub use crate::request::{ControlAsk, Wait};
use crate::request::{NamedWindow, Requests};
use crate::session::Sessions;
use std::collections::BTreeMap;

pub type DisplayId = u32;
pub type WindowId = u32;

/// A display's role in window ownership. A test stage may supply the User
/// role without changing the hardware's identity or the placement rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayRole {
    User,
    Agent,
    Closet,
}

impl DisplayRole {
    pub fn from_hardware(vendor: u32, model: u32, simulated_user: bool) -> Self {
        match (vendor, model) {
            (0x4145, 1) => Self::Closet,
            (0x5353, _) if !simulated_user => Self::Agent,
            _ => Self::User,
        }
    }

    /// Only a user's window can be offered in a Window Request.
    pub fn accepts_window_request(self) -> bool {
        self == Self::User
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn max_x(&self) -> f64 {
        self.x + self.width
    }
    pub fn max_y(&self) -> f64 {
        self.y + self.height
    }
    pub fn mid(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.max_x() && y >= self.y && y < self.max_y()
    }
    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.max_x()
            && other.x < self.max_x()
            && self.y < other.max_y()
            && other.y < self.max_y()
    }
    pub fn offset(&self, dx: f64, dy: f64) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.width, self.height)
    }
    pub fn inset(&self, dx: f64, dy: f64) -> Rect {
        Rect::new(
            self.x + dx,
            self.y + dy,
            self.width - 2.0 * dx,
            self.height - 2.0 * dy,
        )
    }
    /// The nearest frame inside `area`: shifted back over the edges it
    /// crosses, and shrunk only where it is larger than `area`.
    pub fn kept_inside(&self, area: &Rect) -> Rect {
        let width = self.width.min(area.width);
        let height = self.height.min(area.height);
        Rect::new(
            self.x.min(area.max_x() - width).max(area.x),
            self.y.min(area.max_y() - height).max(area.y),
            width,
            height,
        )
    }
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect::new(
            x,
            y,
            self.max_x().max(other.max_x()) - x,
            self.max_y().max(other.max_y()) - y,
        )
    }
}

/// One app window, by owner process and window id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WindowTarget {
    pub pid: i32,
    pub window_id: WindowId,
}

/// The Agent Session an Agent Display belongs to.
#[derive(Clone, PartialEq, Debug)]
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
    pub connection: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndReason {
    /// The agent called end_display.
    Finished,
    /// Its control connection closed.
    Disconnected,
    /// The user closed it while the agent was using it.
    ClosedByUser,
}

impl EndReason {
    /// Whether the display's Handovers go back to the user as it ends.
    /// When the Agent Session stops, by end_display or a closed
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// Opened by the Agent Session: through launch_app, or by an action in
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
            Origin::Launched => "launched",
            Origin::Placed => "placed",
            Origin::HandedOver => "handedOver",
            Origin::Found => "found",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Disposition {
    Keep,
    Close,
}

impl Disposition {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "keep" => Some(Disposition::Keep),
            "close" => Some(Disposition::Close),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Disposition::Keep => "keep",
            Disposition::Close => "close",
        }
    }
}

/// Where a handed-over window lived before, so it can go back there.
#[derive(Clone, PartialEq, Debug)]
pub struct Home {
    /// Global frame, top-left origin.
    pub frame: Rect,
    /// The AeroSpace workspace, when AeroSpace manages the window.
    pub workspace: Option<String>,
    /// The user had it minimized to the Dock: it goes back there (#221).
    pub minimized: bool,
    /// The macOS Space it was on when it came from another one, not the
    /// display's (#413): it goes back to that Space with its frame.
    pub space: Option<u64>,
}

impl Home {
    /// The home of a window brought out of the Dock, at `frame`, its frame
    /// there: back in the Dock, whatever Accessibility said of it before.
    pub fn from_dock(frame: Rect) -> Home {
        Home {
            frame,
            workspace: None,
            minimized: true,
            space: None,
        }
    }

    /// The macOS Space the window goes back to on its way home, once its
    /// frame is back: the one it came from, while that is still one of the
    /// user's desktops (`user_spaces`). None for a window AeroSpace files in
    /// a workspace, which AeroSpace places, and for one going back to the
    /// Dock.
    pub fn space_to_restore(&self, user_spaces: &[u64]) -> Option<u64> {
        let space = self.space?;
        (self.workspace.is_none() && !self.minimized && user_spaces.contains(&space))
            .then_some(space)
    }
}

/// What a take-back changed on a display, for [`Display::give_back_failed`]
/// when the window couldn't leave it.
#[derive(Clone, PartialEq, Debug)]
pub struct GivenBack {
    pub target: WindowTarget,
    /// The window's record before, with its home.
    pub record: Option<Record>,
    was_returned: bool,
    serial: u64,
    /// Its place on the Transit Display, when it left that (ADR 0031).
    transit: Option<crate::transit::InTransit>,
}

impl GivenBack {
    pub fn home(&self) -> Option<Home> {
        self.record.as_ref().and_then(|r| r.home.clone())
    }
}

#[derive(Clone, PartialEq, Debug)]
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
    serial: u64,
    pub target: WindowTarget,
    pub authority: Authority,
    pub revokes: u64,
    /// The record the claim replaced.
    pub before: Option<Record>,
    /// The user had taken the window back before.
    pub was_returned: bool,
}

/// A window place_window moved from one of a session's displays to
/// another, with what `Displays::undo_move` puts back if it didn't arrive.
#[derive(Clone, PartialEq, Debug)]
pub struct Moved {
    pub from: DisplayId,
    pub to: DisplayId,
    from_lifetime: u64,
    to_lifetime: u64,
    /// Source display's per-window record serial left by `move_between`
    /// (after forgetting `window` on `from`), so rollback never clobbers a
    /// newer record or Hand Over on `from` (#413).
    from_serial: u64,
    /// Destination display's per-window record serial assigned by `move_between`,
    /// so rollback never clobbers a newer Hand Over or placement (#413).
    pub to_serial: u64,
    pub target: WindowTarget,
    /// The source display's record of the window, if it had one.
    record: Option<Record>,
    /// The destination's record before, if it had one.
    before_to: Option<Record>,
}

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

pub struct Display<H> {
    pub id: DisplayId,
    /// Monotonic attachment/creation lifetime assigned by `Displays`.
    /// Distinguishes a reused display id from a detached or ended instance.
    pub lifetime: u64,
    pub kind: DisplayKind,
    pub name: String,
    /// Logical size in points.
    pub width: f64,
    pub height: f64,
    /// None for displays the user created from Peek.
    pub owner: Option<Owner>,
    /// Optional declared purpose for this display (`use_display`, #412).
    pub purpose: Option<String>,
    /// Optional declared duration in seconds (`use_display`, #412).
    pub expect_secs: Option<u64>,
    /// Monotonic timestamp (ms) when `owner.connection` closed, while waiting
    /// out the disconnect grace period before ending (#189).
    pub disconnected_at_ms: Option<u64>,
    /// Set once the owning Agent Session stopped using the display.
    pub ended: Option<EndReason>,
    /// Windows Agent Screen put on this display, by id.
    pub records: BTreeMap<WindowId, Record>,
    /// Processes launch_app started for this display. Their windows are
    /// the Agent Session's wherever they open; other apps' may be the user's.
    pub started: std::collections::BTreeSet<i32>,
    /// Windows the user took back. They are the user's from then on, even
    /// in an app the agent started.
    pub returned: std::collections::BTreeSet<WindowId>,
    /// Original records of windows removed by `give_back`, retained so
    /// stranded Review Display recovery preserves exact origin and home (#414).
    pub returned_records: BTreeMap<WindowId, Record>,
    /// Windows an app the agent started made with no agent action just
    /// before: the user's doing.
    pub user_made: std::collections::BTreeSet<WindowId>,
    /// Apps the agent started that the user took back a window of.
    pub released: std::collections::BTreeSet<i32>,
    /// The user is operating the display in the Viewer; agent input is refused.
    pub takeover: bool,
    /// The Takeover's watch for Done Signals (ADR 0027).
    pub(crate) takeover_watch: crate::takeover_end::Watch,
    /// The open Help, Control and Window Requests, and the agent's waits
    /// for the user.
    pub requests: Requests,
    /// Keyboard Borrows running on the display (ADR 0008). Calls can
    /// overlap: one that loses the session's input lock returns while
    /// another still types, so each call returns only its own.
    keyboard_borrows: u32,
    pub pointer: Option<AgentPointer>,
    pub(crate) handover_serial: u64,
    /// Monotonic per-window record version on this display, bumped whenever a
    /// record is claimed, moved, handed over, transferred, or forgotten (#413).
    record_serial: BTreeMap<WindowId, u64>,
    next_record_serial: u64,
    /// The latest give-back of each window, by serial: only that one's
    /// failure may put the window's record back.
    given_back: BTreeMap<WindowId, u64>,
    give_back_serial: u64,
    pub(crate) handing_over: BTreeMap<WindowId, u64>,
    /// Windows that went from this display to another Agent Session
    /// (ADR 0017, ADR 0030): no longer its own. Its session hears of them
    /// in `turns`.
    pub given: std::collections::BTreeSet<WindowId>,
    /// The platform display. Only held: dropping it removes the display.
    #[allow(dead_code)]
    pub handle: H,
}

impl<H> Display<H> {
    pub fn is_virtual(&self) -> bool {
        self.kind == DisplayKind::Virtual
    }

    pub fn is_user_display(&self) -> bool {
        self.kind == DisplayKind::User
    }

    pub fn is_ended(&self) -> bool {
        self.ended.is_some()
    }

    /// The agent is typing through the user's input method, which takes
    /// the user's keyboard for that time (ADR 0008).
    pub fn keyboard_borrowed(&self) -> bool {
        self.keyboard_borrows > 0
    }

    /// A Keyboard Borrow starts.
    pub fn borrow_keyboard(&mut self) {
        self.keyboard_borrows += 1;
    }

    /// A Keyboard Borrow that `borrow_keyboard` started has returned.
    pub fn return_keyboard(&mut self) {
        self.keyboard_borrows = self.keyboard_borrows.saturating_sub(1);
    }

    /// Display Label: "Claude Code · Book flights".
    pub fn label(&self) -> String {
        match &self.owner {
            Some(owner) => format!("{} · {}", owner.client, owner.title),
            None => self.name.clone(),
        }
    }

    /// The client's name for copy: "Codex", "Claude Code".
    pub fn agent_name(&self) -> &str {
        self.owner
            .as_ref()
            .map(|o| o.client.as_str())
            .unwrap_or("agent")
    }

    /// The agent has to wait for the user before it carries on.
    pub fn awaits_user(&self) -> bool {
        self.takeover || self.requests.is_open(crate::request::Kind::Help)
    }

    /// The user can click, scroll and type on the display's windows in the
    /// Viewer. A live display's windows take the user's input, which takes
    /// the display over from its agent (`begin_takeover`). A Review or
    /// Disconnected display accepts no agent input, but its windows are
    /// still the user's to use until they close it. Only the Dismissal
    /// sheet over the picture stops the user's input, which the Viewer
    /// decides.
    pub fn user_operable(&self) -> bool {
        match self.ended {
            None => true,
            Some(EndReason::Finished | EndReason::ClosedByUser | EndReason::Disconnected) => true,
        }
    }

    /// A live Agent Display: an Agent Session still uses it.
    pub fn is_live(&self) -> bool {
        self.owner.is_some() && !self.is_ended()
    }

    /// The Agent Session using this display, while one does.
    pub fn session(&self) -> Option<&str> {
        self.owner
            .as_ref()
            .filter(|_| !self.is_ended())
            .map(|o| o.session_key.as_str())
    }

    /// The owning session's key even after this display entered Review, so
    /// session-wide Take Back / user-made checks cover ended Review Displays
    /// of the same session too (#413).
    pub(crate) fn owner_session(&self) -> Option<&str> {
        self.owner.as_ref().map(|o| o.session_key.as_str())
    }

    /// Who has this display, as place_window names it to the session with
    /// key `asking`: the asking session's own live display is Mine, never
    /// another session's (ADR 0016).
    pub fn holder(&self, asking: Option<&str>) -> crate::placement::Holder {
        use crate::placement::Holder;
        if self.is_ended() {
            Holder::Review
        } else if self.owner.is_some() && self.session() == asking {
            Holder::Mine
        } else if self.owner.is_some() {
            Holder::OtherSession
        } else if self.is_virtual() {
            Holder::Unheld
        } else {
            Holder::Other
        }
    }

    /// A live Agent Display no Agent Session holds, such as one the user
    /// made with Peek's +. Its windows are the user's, as on their screen:
    /// place_window takes or asks for them as the Autonomy Mode allows (ADR
    /// 0017, amended 2026-12-11).
    pub fn is_unheld(&self) -> bool {
        self.is_virtual() && self.owner.is_none() && !self.is_ended()
    }

    pub(crate) fn bump_record_serial(&mut self, window: WindowId) -> u64 {
        self.next_record_serial += 1;
        let serial = self.next_record_serial;
        self.record_serial.insert(window, serial);
        serial
    }

    pub fn record_serial(&self, window: WindowId) -> Option<u64> {
        self.record_serial.get(&window).copied()
    }

    pub fn is_handing_over(&self, window: WindowId) -> bool {
        self.handing_over.contains_key(&window)
    }

    pub fn handing_over_serial(&self, window: WindowId) -> Option<u64> {
        self.handing_over.get(&window).copied()
    }

    /// Record a window Agent Screen put here. A Handover stays a Handover even
    /// if the agent places the same window again.
    pub fn claim(&mut self, target: WindowTarget, origin: Origin, home: Option<Home>) {
        // Back on this display: no longer given away.
        self.given.remove(&target.window_id);
        if let Some(handed) = self
            .records
            .get_mut(&target.window_id)
            .filter(|r| r.origin == Origin::HandedOver)
        {
            // Placed here again: no longer away on its own.
            handed.left = false;
            self.bump_record_serial(target.window_id);
            return;
        }
        // Handed over again after a take-back: the agent's once more.
        self.returned.remove(&target.window_id);
        self.returned_records.remove(&target.window_id);
        self.records.insert(
            target.window_id,
            Record {
                target,
                origin,
                disposition: None,
                home,
                left: false,
            },
        );
        self.bump_record_serial(target.window_id);
    }

    pub fn forget(&mut self, window: WindowId) {
        self.records.remove(&window);
        self.handing_over.remove(&window);
        self.bump_record_serial(window);
    }

    /// The user takes a window back: it leaves the records for good.
    /// Taking one window back makes its app the user's: none of its
    /// windows is the agent's to place any more. `Displays::give_back`
    /// also keeps the session's Window Access off the window and releases
    /// the app on the session's other displays.
    fn give_back(&mut self, target: WindowTarget) -> GivenBack {
        let record = self.records.get(&target.window_id).cloned();
        self.forget(target.window_id);
        let was_returned = !self.returned.insert(target.window_id);
        if let Some(ref r) = record {
            self.returned_records.insert(target.window_id, r.clone());
        }
        if self.started.remove(&target.pid) {
            self.released.insert(target.pid);
        }
        self.give_back_serial += 1;
        self.given_back
            .insert(target.window_id, self.give_back_serial);
        GivenBack {
            target,
            record,
            was_returned,
            serial: self.give_back_serial,
            transit: None,
        }
    }

    /// The window of a give-back is still on this display: its app kept it,
    /// or nothing could move it. It shows and works as before, with its
    /// record and home, so the user or the agent can try again. The user's
    /// word still stands for the rest: no Window Access covers the window,
    /// and its app stays theirs. Nothing changes when the window was placed
    /// here again or given back again meanwhile, or was the user's already
    /// before. True when the window is no longer marked returned.
    pub fn give_back_failed(&mut self, given: GivenBack) -> bool {
        let window = given.target.window_id;
        if given.was_returned
            || self.given_back.get(&window) != Some(&given.serial)
            || self.records.contains_key(&window)
            || !self.returned.remove(&window)
        {
            return false;
        }
        if let Some(record) = given.record {
            self.returned_records.remove(&window);
            self.records.insert(window, record);
            self.bump_record_serial(window);
        }
        true
    }

    /// Whether a window off every display is the agent's to place: one of
    /// an app it started, or one this display recorded that has left it,
    /// as when its app put it back on the user's screen (#19, #47). Not
    /// one another display records, the user made while using the app, or
    /// took back.
    pub fn is_stray(&self, target: WindowTarget, recorded_elsewhere: bool) -> bool {
        (self.started.contains(&target.pid) || self.records.contains_key(&target.window_id))
            && !recorded_elsewhere
            && !self.returned.contains(&target.window_id)
            && !self.user_made.contains(&target.window_id)
            && !self.given.contains(&target.window_id)
    }

    /// A stray must also be outside every Agent Display. The platform
    /// supplies the source display's role; ownership still decides whose
    /// window it is and whether another display already records it.
    pub fn is_stray_from(
        &self,
        target: WindowTarget,
        recorded_elsewhere: bool,
        source: DisplayRole,
        held_on_source: bool,
    ) -> bool {
        source != DisplayRole::Closet
            && !(source == DisplayRole::Agent && held_on_source)
            && self.is_stray(target, recorded_elsewhere)
    }

    /// The user's windows on this display, which go back to them.
    pub fn handovers(&self) -> Vec<WindowTarget> {
        self.records
            .values()
            .filter(|r| r.origin == Origin::HandedOver)
            .map(|r| r.target)
            .collect()
    }

    /// Whether the user is in control, which pauses Window Access.
    pub fn access_paused(&self) -> bool {
        self.takeover
    }

    /// The Agent Session's verdict on a window. It can change its mind any time.
    pub fn set_disposition(&mut self, target: WindowTarget, disposition: Disposition) {
        self.records
            .entry(target.window_id)
            .or_insert(Record {
                target,
                origin: Origin::Found,
                disposition: None,
                home: None,
                left: false,
            })
            .disposition = Some(disposition);
    }
}

/// Canonical owners of windows eligible for Space regather (`window_id -> (display_id, pid)`).
pub type SpaceEligibleMap = BTreeMap<WindowId, (DisplayId, i32)>;

/// Snapshot of active records per `(display, window)`: `(display_lifetime,
/// record_serial, handing_over_serial)` so off-thread move lanes can reject
/// stale ownership or newer Hand Overs atomically (#413).
pub type RecordSerialsMap = BTreeMap<(DisplayId, WindowId), (u64, u64, Option<u64>)>;

pub struct Displays<H> {
    pub list: Vec<Display<H>>,
    next_lifetime: u64,
    /// The Agent Sessions using these displays: each one's live displays
    /// and Window Access (ADR 0016).
    pub sessions: Sessions,
    /// Why the last displays ended, and whose they were, kept after they
    /// are gone: the agent gets the reason, not "does not exist", for them
    /// (#326).
    pub endings: Endings,
    /// Optional shared snapshot updated automatically whenever window records
    /// or display states change (L3).
    owners_sink: Option<std::sync::Arc<std::sync::RwLock<BTreeMap<WindowId, DisplayId>>>>,
    /// Optional shared snapshot of windows eligible for Space regather:
    /// canonical owner is a live virtual display not in Takeover, record not
    /// returned/given/left (`window_id -> (display_id, pid)`).
    space_eligible_sink: Option<std::sync::Arc<std::sync::RwLock<SpaceEligibleMap>>>,
    /// Optional shared snapshot of active per-display record serials and
    /// handover markers (`(display_id, window_id) -> (lifetime, record_serial,
    /// handing_over_serial)`).
    record_serials_sink: Option<std::sync::Arc<std::sync::RwLock<RecordSerialsMap>>>,
    /// Optional shared snapshot of `unheld_ids`, for code off the main
    /// thread that returns a window to one of them.
    unheld_sink: Option<std::sync::Arc<std::sync::RwLock<Vec<DisplayId>>>>,
    /// Every window's Window Turn: its holder's state, the session it goes
    /// back to and the sessions in line for it (ADR 0030).
    pub turns: crate::window_turn::Turns,
    /// The Transit Display and the user's windows waiting on it (ADR 0031).
    pub transit: crate::transit::Transit,
}

impl<H> Default for Displays<H> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next_lifetime: 0,
            sessions: Sessions::default(),
            endings: Endings::new(),
            owners_sink: None,
            space_eligible_sink: None,
            record_serials_sink: None,
            unheld_sink: None,
            turns: Default::default(),
            transit: Default::default(),
        }
    }
}

/// Claude scales down any image over 1568 px on its long edge or about
/// 1.15 megapixels, and then reads coordinates in the smaller image. The
/// default display fits that budget, so screenshot pixels are points.
pub const DEFAULT_SIZE: (f64, f64) = (1280.0, 800.0);

/// A Help Request carries at most this many steps, each at most this long:
/// the user reads them beside the display while doing them.
pub const HELP_STEPS: usize = 5;
pub const HELP_STEP_CHARS: usize = 160;

/// A Help Request's steps, trimmed; why they can't be shown otherwise.
pub fn help_steps(steps: Vec<String>) -> Result<Vec<String>, String> {
    if steps.len() > HELP_STEPS {
        return Err(format!("give at most {HELP_STEPS} steps"));
    }
    steps
        .into_iter()
        .map(|step| {
            let step = step.trim();
            if step.is_empty() {
                Err("a step is empty".to_string())
            } else if step.chars().count() > HELP_STEP_CHARS {
                Err(format!("keep each step under {HELP_STEP_CHARS} characters"))
            } else {
                Ok(step.to_string())
            }
        })
        .collect()
}

/// Which apps a recording of a display hears: those whose every window is
/// on it. macOS separates audio by app, not by window, so an app with a
/// window anywhere else, such as the user's own browser, is left out
/// rather than let the user's sound in. A window is on the display when
/// it is on screen and its center is there; any other window, hidden and
/// minimized ones included, is elsewhere. `windows` is each window's app
/// (pid), global bounds and whether it is on screen. Returns the apps heard
/// and the apps with a window on the display that are left out.
pub fn heard_apps(
    windows: &[(i32, Rect, bool)],
    display: &Rect,
) -> (
    std::collections::BTreeSet<i32>,
    std::collections::BTreeSet<i32>,
) {
    use std::collections::BTreeSet;
    let here = |(_, b, shown): &&(i32, Rect, bool)| *shown && display.contains(b.mid());
    let on: BTreeSet<i32> = windows.iter().filter(here).map(|w| w.0).collect();
    let elsewhere: BTreeSet<i32> = windows.iter().filter(|w| !here(w)).map(|w| w.0).collect();
    on.iter().copied().partition(|pid| !elsewhere.contains(pid))
}

/// The serial for a new display: the lowest from `first` that no display
/// holds. macOS keeps a ColorSync record for every display serial it has
/// seen, and WindowServer reads all of them once per online display each
/// time displays change, giving up after 50 ms and asking again every 5 s.
/// Counting serials up grows that list without end; reusing them bounds it
/// to the most displays held at once.
pub fn lowest_free_serial(first: u32, taken: &std::collections::BTreeSet<u32>) -> u32 {
    (first..)
        .find(|serial| !taken.contains(serial))
        .expect("a free serial")
}

/// Serials from an instance's first that each keep one display size
/// (`SerialSizes`), within the ones ColorSync reclaim keeps (16).
pub const SIZE_SLOTS: u32 = 8;

/// The size each serial of an instance was last leased for, in points,
/// with when (seconds since 1970). WindowServer keeps one stored
/// arrangement per set of display identities, and a serial is part of a
/// display's identity: a serial leased at one size, then another, has its
/// set's arrangement replaced each time, and macOS mirrors the next
/// display of the first size again (#220). One serial per size keeps each
/// size's arrangement, at the cost of a ColorSync record per size (at
/// most `SIZE_SLOTS`).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct SerialSizes {
    pub serials: BTreeMap<u32, ((u32, u32), u64)>,
}

impl SerialSizes {
    /// The serial for a new display of `size` from `first`, none of
    /// `taken`: a free one last leased at this size; else one never
    /// leased; else the one leased longest ago, which costs that size its
    /// arrangement, unless a display of this size is held already, as a
    /// second spare of the default size would be; else, as past
    /// `SIZE_SLOTS` held at once, the lowest free past the slots.
    pub fn serial_for(
        &self,
        first: u32,
        taken: &std::collections::BTreeSet<u32>,
        size: (u32, u32),
    ) -> u32 {
        let free: Vec<u32> = (first..first + SIZE_SLOTS)
            .filter(|s| !taken.contains(s))
            .collect();
        free.iter()
            .copied()
            .find(|s| self.serials.get(s).is_some_and(|&(z, _)| z == size))
            .or_else(|| free.iter().copied().find(|s| !self.serials.contains_key(s)))
            .or_else(|| {
                let held = taken
                    .iter()
                    .any(|s| self.serials.get(s).is_some_and(|&(z, _)| z == size));
                free.iter()
                    .copied()
                    .filter(|_| !held)
                    .min_by_key(|s| self.serials.get(s).map_or(0, |&(_, t)| t))
            })
            .unwrap_or_else(|| lowest_free_serial(first + SIZE_SLOTS, taken))
    }

    /// `serial` was leased for `size` at `at`.
    pub fn leased(&mut self, serial: u32, size: (u32, u32), at: u64) {
        self.serials.insert(serial, (size, at));
    }

    pub fn to_json(&self) -> serde_json::Value {
        let rows: Vec<[u64; 4]> = self
            .serials
            .iter()
            .map(|(&s, &((w, h), t))| [s.into(), w.into(), h.into(), t])
            .collect();
        serde_json::json!({ "serials": rows })
    }

    /// None for anything but what `to_json` writes.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let mut out = Self::default();
        for row in value.get("serials")?.as_array()? {
            let n = |i: usize| -> Option<u32> { row.get(i)?.as_u64()?.try_into().ok() };
            let at = row.get(3)?.as_u64()?;
            if row.as_array()?.len() != 4 {
                return None;
            }
            out.serials.insert(n(0)?, ((n(1)?, n(2)?), at));
        }
        Some(out)
    }
}

/// A window frame place_window asked for, in screenshot pixels from the
/// display's top-left corner. A part left out keeps the window's own.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct FrameRequest {
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

impl FrameRequest {
    pub fn is_empty(&self) -> bool {
        self.x.is_none() && self.y.is_none() && self.width.is_none() && self.height.is_none()
    }

    /// The global frame in points for a window now at `current`, on a
    /// display at `area`, both global points; `scale` is screenshot pixels
    /// per point. The frame stays inside the display: past an edge, part of
    /// the window would show on the user's screen.
    pub fn resolve(&self, current: Rect, area: Rect, scale: f64) -> Rect {
        self.resolve_with_top_inset(current, area, scale, 0.0)
    }

    /// Resolve against the display's usable area while keeping screenshot
    /// coordinates relative to the full display, including its reserved top.
    pub fn resolve_with_top_inset(
        &self,
        current: Rect,
        area: Rect,
        scale: f64,
        reserved_top: f64,
    ) -> Rect {
        let points = |px: Option<f64>| px.map(|v| v / scale);
        let usable = usable_area(area, reserved_top);
        Rect::new(
            points(self.x).map_or(current.x, |x| area.x + x),
            points(self.y).map_or(current.y, |y| area.y + y),
            points(self.width).unwrap_or(current.width),
            points(self.height).unwrap_or(current.height),
        )
        .kept_inside(&usable)
    }
}

/// Where a display's windows may sit: all of it but the strip at the top
/// that holds the user's menu bar. A window's top edge under the strip
/// can't be clicked: a click there reaches the user's front app.
pub fn usable_area(area: Rect, reserved_top: f64) -> Rect {
    let top = reserved_top.clamp(0.0, area.height);
    Rect::new(area.x, area.y + top, area.width, area.height - top)
}

/// A global frame in points as screenshot pixels from the top-left corner
/// of the display at `area`: the space list_windows reports.
pub fn frame_in_shot(frame: Rect, area: Rect, scale: f64) -> Rect {
    let px = |v: f64| (v * scale).round();
    Rect::new(
        px(frame.x - area.x),
        px(frame.y - area.y),
        px(frame.width),
        px(frame.height),
    )
}

/// Screenshot pixels per display point: 1 within the image budget, less for
/// a larger display, so the agent's coordinates and its image agree.
pub fn shot_scale((width, height): (f64, f64)) -> f64 {
    const LONG_EDGE: f64 = 1568.0;
    const PIXELS: f64 = 1_150_000.0;
    (LONG_EDGE / width.max(height))
        .min((PIXELS / (width * height)).sqrt())
        .min(1.0)
}

impl<H> Displays<H> {
    /// Bind a shared `recorded_owners` map that `Displays` updates automatically
    /// on every record or display lifecycle mutation (L3).
    pub fn bind_recorded_owners(
        &mut self,
        sink: std::sync::Arc<std::sync::RwLock<BTreeMap<WindowId, DisplayId>>>,
    ) {
        self.owners_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared map of windows eligible for Space regather, updated
    /// synchronously on every record, leave, Takeover, or lifecycle mutation.
    pub fn bind_space_eligible(
        &mut self,
        sink: std::sync::Arc<std::sync::RwLock<SpaceEligibleMap>>,
    ) {
        self.space_eligible_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared map of active `(display, window)` record serials and
    /// handover markers, updated synchronously on every ownership mutation (#413).
    pub fn bind_record_serials(
        &mut self,
        sink: std::sync::Arc<std::sync::RwLock<RecordSerialsMap>>,
    ) {
        self.record_serials_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared list of `unheld_ids`, updated with every display
    /// lifecycle mutation.
    pub fn bind_unheld(&mut self, sink: std::sync::Arc<std::sync::RwLock<Vec<DisplayId>>>) {
        self.unheld_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Live Agent Displays no Agent Session holds (`Display::is_unheld`),
    /// other than the Transit Display, which has its own rules (ADR 0031).
    /// place_window offers their windows as the user's (ADR 0017).
    pub fn unheld_ids(&self) -> Vec<DisplayId> {
        self.list
            .iter()
            .filter(|d| d.is_unheld() && self.transit.display != Some(d.id))
            .map(|d| d.id)
            .collect()
    }

    pub(crate) fn publish_recorded_owners(&self) {
        if let Some(sink) = &self.owners_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.recorded_owners();
        }
        if let Some(sink) = &self.space_eligible_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.space_eligible();
        }
        if let Some(sink) = &self.record_serials_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.recorded_serials();
        }
        if let Some(sink) = &self.unheld_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.unheld_ids();
        }
    }

    pub fn claim_on(
        &mut self,
        id: DisplayId,
        target: WindowTarget,
        origin: Origin,
        home: Option<Home>,
    ) -> Option<u64> {
        let d = self.get_mut(id)?;
        d.claim(target, origin, home);
        let serial = d.record_serial(target.window_id);
        self.publish_recorded_owners();
        serial
    }

    /// Put `record` back on display `id` exactly as it was, with its Origin,
    /// home, disposition and `left`, when a claim that took it over failed.
    /// Nothing changes when `id` already records the window again.
    pub fn restore_record(&mut self, id: DisplayId, record: Record) -> bool {
        let window = record.target.window_id;
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        if d.records.contains_key(&window) {
            return false;
        }
        d.records.insert(window, record);
        d.bump_record_serial(window);
        self.publish_recorded_owners();
        true
    }

    /// The origin for a window of app `pid` that Agent Screen adopts or
    /// settles onto `id`. A further window of an app the user handed over
    /// belongs to the user too, so it goes back instead of closing; an app
    /// the agent launched keeps `Launched`.
    pub fn adopted_origin(&self, id: DisplayId, pid: i32) -> Origin {
        let Some(d) = self.get(id) else {
            return Origin::Launched;
        };
        if d.started.contains(&pid) {
            return Origin::Launched;
        }
        let of_app = || d.records.values().filter(|r| r.target.pid == pid);
        if of_app().any(|r| r.origin == Origin::HandedOver)
            && of_app().all(|r| r.origin != Origin::Launched)
        {
            Origin::HandedOver
        } else {
            Origin::Launched
        }
    }

    /// A regather saw `window`, recorded on `id`, leave on its own (`left`)
    /// or come home again.
    pub fn mark_left_on(&mut self, id: DisplayId, window: WindowId, left: bool) {
        if let Some(record) = self.get_mut(id).and_then(|d| d.records.get_mut(&window)) {
            record.left = left;
            self.publish_recorded_owners();
        }
    }

    /// Display `id` lets `window` go: it closed, or left on its own. Its
    /// Window Turn there goes with it (ADR 0030).
    pub fn forget_on(&mut self, id: DisplayId, window: WindowId) {
        if let Some(d) = self.get_mut(id) {
            d.forget(window);
            self.turns.forget_held(id, window);
            self.publish_recorded_owners();
        }
    }

    pub fn give_back_failed_on(&mut self, id: DisplayId, given: GivenBack) -> bool {
        let transit = given.transit.clone();
        let restored = self.get_mut(id).is_some_and(|d| d.give_back_failed(given));
        if restored {
            // Still on the Transit Display: it waits there again.
            if let Some(waiting) = transit.filter(|_| self.transit.display == Some(id)) {
                self.transit.arrive(id, waiting);
            }
            self.publish_recorded_owners();
        }
        restored
    }

    /// Display `id` lets `window` go only if its record serial still matches
    /// `expected` (when provided) and no newer Hand Over is in flight (#413).
    pub fn forget_on_if(&mut self, id: DisplayId, window: WindowId, expected: Option<u64>) {
        let matches = self.get(id).is_some_and(|d| {
            !d.handing_over.contains_key(&window)
                && expected.is_none_or(|s| d.record_serial(window) == Some(s))
        });
        if matches {
            self.forget_on(id, window);
        }
    }

    /// Whether `window` was taken back on `id` or any display (live or Review)
    /// of its session (#413).
    pub(crate) fn returned_in_session(&self, id: DisplayId, window: WindowId) -> bool {
        let Some(d) = self.get(id) else {
            return false;
        };
        if d.returned.contains(&window) {
            return true;
        }
        d.owner_session().is_some_and(|key| {
            self.list.iter().any(|o| {
                o.id != id && o.owner_session() == Some(key) && o.returned.contains(&window)
            })
        })
    }

    /// A placement of `window` on `id` failed: put its record back as it
    /// was before, `record`. A mark a regather put on the record while the
    /// placement ran stays: the window left on its own meanwhile, and that
    /// regather may be over.
    pub fn restore_record_on(&mut self, id: DisplayId, window: WindowId, record: Option<Record>) {
        self.restore_record_on_if(id, window, None, record);
    }

    /// Like `restore_record_on`, but refuses to overwrite a record whose
    /// serial changed or that has a Hand Over in flight (#413).
    pub fn restore_record_on_if(
        &mut self,
        id: DisplayId,
        window: WindowId,
        expected: Option<u64>,
        record: Option<Record>,
    ) {
        let returned = self.returned_in_session(id, window);
        if let Some(d) = self.get_mut(id) {
            if d.handing_over.contains_key(&window)
                || expected.is_some_and(|s| d.record_serial(window) != Some(s))
            {
                return;
            }
            match record {
                // The user took it back meanwhile: it stays theirs (#413).
                Some(_) if returned => d.forget(window),
                Some(mut record) => {
                    record.left |= d.records.get(&window).is_some_and(|r| r.left);
                    d.records.insert(window, record);
                    d.bump_record_serial(window);
                }
                None => d.forget(window),
            }
            self.publish_recorded_owners();
        }
    }

    /// Re-register `ids` in `queue` using each display's current `Owner` after
    /// a reconnect or overlapping-connection migration (H1).
    pub fn register_queue_owners(&self, queue: &mut crate::input_queue::Queue, ids: &[DisplayId]) {
        for &id in ids {
            if let Some(owner) = self.get(id).and_then(|d| d.owner.as_ref()) {
                let _ = queue.register(owner.session_key.clone(), owner.connection, id);
            }
        }
    }

    pub fn add(
        &mut self,
        id: DisplayId,
        name: String,
        size: (f64, f64),
        owner: Option<Owner>,
        handle: H,
    ) {
        // A spare display comes back under its old id.
        self.endings.forget(id);
        let mut owner = owner;
        if let Some(owner) = &mut owner {
            // Numbered as it joins, so parallel create_display calls of
            // one session never get the same Display Label.
            owner.title = self.distinct_title(&owner.session_key, &owner.title);
            self.sessions.join(&owner.session_key, id);
            self.sessions
                .note_connection(&owner.session_key, owner.connection);
        }
        self.next_lifetime += 1;
        self.list.push(Display {
            id,
            lifetime: self.next_lifetime,
            kind: DisplayKind::Virtual,
            name,
            width: size.0,
            height: size.1,
            owner,
            purpose: None,
            expect_secs: None,
            disconnected_at_ms: None,
            ended: None,
            records: BTreeMap::new(),
            started: Default::default(),
            returned: Default::default(),
            returned_records: BTreeMap::new(),
            user_made: Default::default(),
            released: Default::default(),
            takeover: false,
            takeover_watch: Default::default(),
            requests: Requests::default(),
            keyboard_borrows: 0,
            pointer: None,
            handover_serial: 0,
            record_serial: BTreeMap::new(),
            next_record_serial: 0,
            given_back: BTreeMap::new(),
            give_back_serial: 0,
            handing_over: BTreeMap::new(),
            given: Default::default(),
            handle,
        });
        self.publish_recorded_owners();
    }

    /// Attach a physical User Display (`use_display`). User Displays do not
    /// count toward `Sessions::MAX_LIVE`, are not reused by `create_display`,
    /// and never become Review Displays when detached.
    pub fn add_user(
        &mut self,
        id: DisplayId,
        name: String,
        size: (f64, f64),
        owner: Owner,
        handle: H,
    ) {
        self.endings.forget(id);
        self.sessions
            .note_connection(&owner.session_key, owner.connection);
        self.next_lifetime += 1;
        self.list.push(Display {
            id,
            lifetime: self.next_lifetime,
            kind: DisplayKind::User,
            name,
            width: size.0,
            height: size.1,
            owner: Some(owner),
            purpose: None,
            expect_secs: None,
            disconnected_at_ms: None,
            ended: None,
            records: BTreeMap::new(),
            started: Default::default(),
            returned: Default::default(),
            returned_records: BTreeMap::new(),
            user_made: Default::default(),
            released: Default::default(),
            takeover: false,
            takeover_watch: Default::default(),
            requests: Requests::default(),
            keyboard_borrows: 0,
            pointer: None,
            handover_serial: 0,
            record_serial: BTreeMap::new(),
            next_record_serial: 0,
            given_back: BTreeMap::new(),
            give_back_serial: 0,
            handing_over: BTreeMap::new(),
            given: Default::default(),
            handle,
        });
    }

    /// Remove a display; returns it so the caller can drop its handle.
    pub fn remove(&mut self, id: DisplayId) -> Option<Display<H>> {
        let index = self.list.iter().position(|d| d.id == id)?;
        let mut display = self.list.remove(index);
        if display.is_virtual()
            && let Some(owner) = &display.owner
        {
            self.sessions.leave(&owner.session_key, id);
        }
        display.requests.end();
        // No Window Turn outlives its display: a new one with this id
        // inherits nothing (ADR 0030).
        self.turns.display_removed(id);
        if self.transit.display == Some(id) {
            self.transit.closed();
        }
        self.publish_recorded_owners();
        Some(display)
    }

    pub fn get(&self, id: DisplayId) -> Option<&Display<H>> {
        self.list.iter().find(|d| d.id == id)
    }

    pub fn get_mut(&mut self, id: DisplayId) -> Option<&mut Display<H>> {
        self.list.iter_mut().find(|d| d.id == id)
    }

    /// Whether display `id` is still in the use a call found it in, when
    /// `session` used it: live, and that Agent Session's. A call that
    /// waited asks again before it acts for the display. An id outlives
    /// its display: one that closed empty stays connected as a Spare, and
    /// the next session's display of its size has its id.
    pub fn in_use_by(&self, id: DisplayId, session: Option<&str>) -> bool {
        self.get(id)
            .is_some_and(|d| !d.is_ended() && d.session() == session)
    }

    /// The generation of live display `id`: its `lifetime`, which every new
    /// display and every Spare reclaim takes fresh from a counter that never
    /// repeats. `None` once it ended or is gone.
    pub fn live_generation(&self, id: DisplayId) -> Option<u64> {
        self.get(id).filter(|d| !d.is_ended()).map(|d| d.lifetime)
    }

    /// Whether display `id` is still the live display a call saw with
    /// `generation`. A same-session Spare reclaim keeps the id and the
    /// session, so only the generation tells it from the display that ended.
    pub fn is_same_live_display(&self, id: DisplayId, generation: u64) -> bool {
        self.live_generation(id) == Some(generation)
    }

    /// Why display `id` ended: a listed one's own reason, or the one kept
    /// after it was removed. `None` while it is live, or for an id this
    /// app never ended.
    pub fn ended_reason(&self, id: DisplayId) -> Option<EndReason> {
        match self.get(id) {
            Some(d) => d.ended,
            None => self.endings.get(id).map(|e| e.reason),
        }
    }

    /// Why display `(id, lifetime)` ended, even if handle `id` was later
    /// reused by a newer lifetime (which clears `id` from `endings`).
    pub fn ended_reason_for_lifetime(&self, id: DisplayId, lifetime: u64) -> Option<EndReason> {
        if let Some(d) = self.get(id)
            && d.lifetime == lifetime
        {
            return d.ended;
        }
        self.endings.reason_for_lifetime(lifetime)
    }

    /// A task title none of the session's live displays has: "Book
    /// flights 2" beside "Book flights", so their Display Labels differ.
    pub fn distinct_title(&self, session_key: &str, title: &str) -> String {
        let taken: Vec<&str> = self
            .of_session(session_key)
            .into_iter()
            .filter_map(|id| self.get(id)?.owner.as_ref())
            .map(|o| o.title.as_str())
            .collect();
        if !taken.contains(&title) {
            return title.to_string();
        }
        (2..)
            .map(|n| format!("{title} {n}"))
            .find(|t| !taken.contains(&t.as_str()))
            .unwrap_or_else(|| title.to_string())
    }

    /// Each live display, by id, with its session and the apps it started
    /// that are still its own: what the app's ledger keeps for the next run
    /// (ADR 0021). A Review Display, a display the user closed, and an app
    /// the user took back are left out, so none is handed on after a
    /// restart (ADR 0016).
    pub fn live_apps(&self) -> Vec<(DisplayId, String, Vec<i32>)> {
        let mut out: Vec<_> = self
            .list
            .iter()
            .filter(|d| d.is_virtual())
            .filter_map(|d| {
                let session = d.session()?;
                Some((
                    d.id,
                    session.to_string(),
                    d.started.iter().copied().collect(),
                ))
            })
            .collect();
        out.sort_by_key(|(id, _, _)| *id);
        out
    }

    /// Each live display for the app's crash/restart ledger, including both
    /// virtual Agent Displays (with their started app pids) and attached
    /// physical User Displays (with no owned apps, so nothing is adopted on
    /// restart).
    pub fn live_ledger_entries(&self) -> Vec<(DisplayId, DisplayKind, String, Vec<i32>)> {
        let mut out: Vec<_> = self
            .list
            .iter()
            .filter_map(|d| {
                let session = d.session()?;
                let apps = if d.kind.capabilities().tracks_windows {
                    d.started.iter().copied().collect()
                } else {
                    Vec::new()
                };
                Some((d.id, d.kind, session.to_string(), apps))
            })
            .collect();
        out.sort_by_key(|(id, _, _, _)| *id);
        out
    }

    /// Virtual Agent Displays (live, Review, or user-created from Peek).
    pub fn virtual_displays(&self) -> impl Iterator<Item = &Display<H>> {
        self.list.iter().filter(|d| d.is_virtual())
    }

    /// Ids of live virtual Agent Displays.
    pub fn live_virtual_ids(&self) -> Vec<DisplayId> {
        self.list
            .iter()
            .filter(|d| d.is_virtual() && d.is_live())
            .map(|d| d.id)
            .collect()
    }

    /// Ids of displays that participate in parking / arrangement.
    pub fn parkable_ids(&self) -> Vec<DisplayId> {
        self.list
            .iter()
            .filter(|d| d.kind.capabilities().participates_in_parking)
            .map(|d| d.id)
            .collect()
    }

    /// Attached physical User Displays, in attach order.
    pub fn user_displays(&self) -> impl Iterator<Item = &Display<H>> {
        self.list
            .iter()
            .filter(|d| d.is_user_display() && d.is_live())
    }

    /// An Agent Session's live displays, oldest first.
    pub fn of_session(&self, session_key: &str) -> Vec<DisplayId> {
        self.sessions.live(session_key).to_vec()
    }

    /// The display a session's `create_display` without `new` reuses: its
    /// latest live one.
    pub fn for_session(&self, session_key: &str) -> Option<&Display<H>> {
        self.sessions
            .get(session_key)
            .and_then(|s| s.current())
            .and_then(|id| self.get(id))
    }

    /// Whether displays `a` and `b` are live displays of one Agent Session.
    pub fn same_session(&self, a: DisplayId, b: DisplayId) -> bool {
        let key = |id| self.get(id).and_then(Display::session);
        key(a).is_some() && key(a) == key(b)
    }

    /// The display with an active Placement, Handover, Launch or Found record
    /// for `window` (not returned to the user and not given to another
    /// session), preferring a live display over a Review Display (#204).
    pub fn recorded_display_of(&self, window: WindowId) -> Option<DisplayId> {
        let active = |d: &Display<H>| {
            d.records.contains_key(&window)
                && !d.returned.contains(&window)
                && !d.given.contains(&window)
        };
        self.list
            .iter()
            .find(|d| d.is_live() && active(d))
            .or_else(|| self.list.iter().find(|d| active(d)))
            .map(|d| d.id)
    }

    /// Snapshot of active recorded window owners (`window_id -> DisplayId`) so
    /// off-thread window queries and repark shifts honor Placement and Handover
    /// records while displays reconfigure (#204). Shares the exact tie-break of
    /// [`Displays::recorded_display_of`]: first live display, then the first
    /// other one.
    pub fn recorded_owners(&self) -> BTreeMap<WindowId, DisplayId> {
        // Live displays first, then every other one: Review Displays and the
        // ones the user made from Peek, which have no session and are
        // neither live nor ended (#289).
        let mut out = BTreeMap::new();
        let live = self.list.iter().filter(|d| d.is_live());
        let rest = self.list.iter().filter(|d| !d.is_live());
        for d in live.chain(rest) {
            for &w in d.records.keys() {
                if !d.returned.contains(&w) && !d.given.contains(&w) {
                    out.entry(w).or_insert(d.id);
                }
            }
        }
        out
    }

    /// Canonical owners for windows eligible to be moved back to their Agent
    /// Display's Space: resolves duplicate records via [`recorded_owners`],
    /// keeps only live session-owned virtual displays not in Takeover, and
    /// skips records marked as having left on their own.
    pub fn space_eligible(&self) -> SpaceEligibleMap {
        let mut out = BTreeMap::new();
        for (window, id) in self.recorded_owners() {
            let Some(d) = self.get(id) else {
                continue;
            };
            if !d.is_virtual() || !d.is_live() || d.takeover {
                continue;
            }
            if let Some(record) = d.records.get(&window)
                && !record.left
            {
                out.insert(window, (id, record.target.pid));
            }
        }
        out
    }

    /// Active per-display record serials and handover markers for every window
    /// currently held (not returned or given away) (#413).
    pub fn recorded_serials(&self) -> RecordSerialsMap {
        let mut out = BTreeMap::new();
        for d in &self.list {
            for &w in d.records.keys() {
                if !d.returned.contains(&w)
                    && !d.given.contains(&w)
                    && let Some(serial) = d.record_serial(w)
                {
                    out.insert((d.id, w), (d.lifetime, serial, d.handing_over_serial(w)));
                }
            }
        }
        out
    }
    /// (such as after an app restart or serial reuse). Windows of apps adopted
    /// into `d.started` are recorded as `Origin::Launched` on `id`; windows no
    /// display owns are returned so the caller can move them back to the user's
    /// screen instead of hiding them on `id`.
    pub fn reconcile_new_display_windows(
        &mut self,
        id: DisplayId,
        on_display: &[WindowTarget],
    ) -> Vec<WindowTarget> {
        let recorded = self.recorded_owners();
        let Some(d) = self.get_mut(id) else {
            return Vec::new();
        };
        let mut unowned = Vec::new();
        for &target in on_display {
            if recorded.contains_key(&target.window_id) {
                continue;
            }
            if d.started.contains(&target.pid)
                && !d.returned.contains(&target.window_id)
                && !d.user_made.contains(&target.window_id)
            {
                d.claim(target, Origin::Launched, None);
            } else {
                unowned.push(target);
            }
        }
        self.publish_recorded_owners();
        unowned
    }

    /// The Window Access of the session using display `id`, which covers
    /// all its displays. None for a Review Display or one the user made.
    pub fn access(&self, id: DisplayId) -> Option<&Access> {
        let key = self.get(id)?.session()?;
        self.sessions.get(key).map(|s| &s.access)
    }

    pub fn access_mut(&mut self, id: DisplayId) -> Option<&mut Access> {
        let key = self.get(id)?.session()?.to_string();
        self.sessions.get_mut(&key).map(|s| &mut s.access)
    }

    /// The Agent Session stopped using the display. Returns false if it had
    /// already ended. The session's Window Access ends with its last live
    /// display (ADR 0016).
    pub fn end(&mut self, id: DisplayId, reason: EndReason) -> bool {
        let Some(display) = self.get_mut(id) else {
            return false;
        };
        if display.is_ended() {
            return false;
        }
        let kind = display.kind;
        let lifetime = display.lifetime;
        let tracks_windows = kind.capabilities().tracks_windows;
        let key = display.owner.as_ref().map(|o| o.session_key.clone());
        display.disconnected_at_ms = None;
        display.ended = Some(reason);
        display.takeover = false;
        display.pointer = None;
        self.endings.record(id, kind, reason, key.clone());
        self.endings.record_lifetime(lifetime, reason);
        if tracks_windows && let Some(key) = key {
            self.sessions.leave(&key, id);
            // Only the agent's own end_display hands its apps on. A display
            // the user closed keeps them, as their word on that work.
            if reason == EndReason::Finished {
                self.hand_on_apps(id, &key);
            }
        }
        // Every request ends, and every wait hears it.
        self.end_requests(id);
        self.publish_recorded_owners();
        true
    }

    /// Display `id` of session `key` ended by end_display while the session goes on: the
    /// apps it started become its latest live display's, with what the
    /// user said of their windows, so their next windows are the session's
    /// strays there and no display holds them against it (ADR 0016). The
    /// windows on `id` keep their records for review; the ones the user
    /// gave to another session stay given (ADR 0017).
    fn hand_on_apps(&mut self, id: DisplayId, key: &str) {
        let Some(to) = self.sessions.get(key).and_then(|s| s.current()) else {
            return;
        };
        let Some(from) = self.get_mut(id) else {
            return;
        };
        let started = std::mem::take(&mut from.started);
        let returned = from.returned.clone();
        let user_made = from.user_made.clone();
        let released = from.released.clone();
        // What went to another session goes too, so the app's window stays
        // out of the session's hands there (ADR 0017).
        let given = from.given.clone();
        if let Some(to) = self.get_mut(to) {
            to.started.extend(started);
            to.returned.extend(returned);
            to.user_made.extend(user_made);
            to.released.extend(released);
            to.given.extend(given);
        }
    }

    /// The live display of the session that started app `pid`, as after
    /// its launch display ended and handed the app on.
    pub fn starter_of(&self, pid: i32) -> Option<DisplayId> {
        self.list
            .iter()
            .find(|d| d.is_live() && d.started.contains(&pid))
            .map(|d| d.id)
    }

    /// The Handovers of ended display `id` to send home now, when its end
    /// reason returns them. The caller gives each back, as the user's Take
    /// Back would, right before moving it, so the others stay recorded
    /// until their turn. The agent's own windows stay for review. A
    /// Handover that then can't leave goes back through
    /// `give_back_failed`, and the dismissal plan returns it later.
    pub fn handovers_at_end(&self, id: DisplayId) -> Vec<WindowTarget> {
        self.get(id)
            .filter(|d| d.ended.is_some_and(EndReason::returns_handovers))
            .map(|d| d.handovers())
            .unwrap_or_default()
    }

    /// Holder liveness for live display `id` at monotonic `now_ms`: session key,
    /// idle / call-in-flight / disconnected duration, and connection state (#189).
    pub fn holder_status_at(
        &self,
        id: DisplayId,
        now_ms: u64,
    ) -> Option<crate::session::HolderStatus> {
        use crate::session::{HolderStatus, Liveness};
        let d = self.get(id).filter(|d| d.is_live())?;
        let owner = d.owner.as_ref()?;
        let liveness = if let Some(at) = d.disconnected_at_ms {
            Liveness::Disconnected {
                disconnected_secs: now_ms.saturating_sub(at) / 1000,
            }
        } else if let Some(s) = self.sessions.get(&owner.session_key) {
            if s.in_flight > 0 {
                let busy_secs = s
                    .in_flight_since_ms
                    .map_or(0, |t| now_ms.saturating_sub(t) / 1000);
                Liveness::InFlight { busy_secs }
            } else {
                let idle_secs = s
                    .last_active_ms
                    .map_or(0, |t| now_ms.saturating_sub(t) / 1000);
                Liveness::Idle { idle_secs }
            }
        } else {
            Liveness::Idle { idle_secs: 0 }
        };
        Some(HolderStatus {
            session_key: owner.session_key.clone(),
            liveness,
        })
    }

    /// Mark every live display owned by `connection` as disconnected at
    /// `now_ms`, starting its grace period before expiry (#189). If another
    /// open connection has already spoken for the display's session (ADR 0016
    /// overlapping MCP server restart), move the display to that connection
    /// instead of starting a grace timer and return its id in the second tuple
    /// element so the caller can re-register its `InputQueue` owner (H1).
    pub fn connection_disconnected_with_migrated(
        &mut self,
        connection: u64,
        now_ms: u64,
    ) -> (usize, Vec<DisplayId>) {
        self.sessions.drop_connection(connection);
        let mut touched_sessions = Vec::new();
        let mut marked = 0;
        let mut migrated = Vec::new();
        for d in &mut self.list {
            if d.is_live()
                && d.disconnected_at_ms.is_none()
                && let Some(owner) = &mut d.owner
                && owner.connection == connection
            {
                let fallback = self
                    .sessions
                    .get(&owner.session_key)
                    .and_then(|s| s.open_connections.iter().next().copied());
                if let Some(other_conn) = fallback {
                    owner.connection = other_conn;
                    migrated.push(d.id);
                } else {
                    d.disconnected_at_ms = Some(now_ms);
                    marked += 1;
                    if !touched_sessions.contains(&owner.session_key) {
                        touched_sessions.push(owner.session_key.clone());
                    }
                }
            }
        }
        for key in touched_sessions {
            let any_connected = self.list.iter().any(|d| {
                d.is_live()
                    && d.disconnected_at_ms.is_none()
                    && d.owner.as_ref().is_some_and(|o| o.session_key == key)
            });
            if !any_connected && let Some(s) = self.sessions.get_mut(&key) {
                s.in_flight = 0;
                s.in_flight_since_ms = None;
            }
        }
        (marked, migrated)
    }

    pub fn connection_disconnected(&mut self, connection: u64, now_ms: u64) -> usize {
        self.connection_disconnected_with_migrated(connection, now_ms)
            .0
    }

    /// Record `connection` as open for `session_key` and rebind any live
    /// displays of `session_key` waiting in their disconnect grace period to
    /// `connection`. Refuses to note or rebind a connection that has already
    /// closed (M1).
    pub fn rebind_disconnected(
        &mut self,
        session_key: &str,
        connection: u64,
        now_ms: u64,
    ) -> Vec<DisplayId> {
        if !self.sessions.note_connection(session_key, connection) {
            return Vec::new();
        }
        let mut rebound = Vec::new();
        for d in &mut self.list {
            if d.is_live()
                && d.disconnected_at_ms.is_some()
                && let Some(owner) = &mut d.owner
                && owner.session_key == session_key
            {
                owner.connection = connection;
                d.disconnected_at_ms = None;
                rebound.push(d.id);
            }
        }
        if !rebound.is_empty()
            && let Some(s) = self.sessions.get_mut(session_key)
        {
            s.last_active_ms = Some(now_ms);
        }
        rebound
    }

    /// End every disconnected display whose grace period `grace_ms` has elapsed
    /// by `now_ms`. Ended displays use `EndReason::Disconnected`, returning
    /// their Handovers to the user (#189).
    pub fn expire_disconnected(&mut self, now_ms: u64, grace_ms: u64) -> Vec<DisplayId> {
        let ids: Vec<DisplayId> = self
            .list
            .iter()
            .filter(|d| {
                d.is_live()
                    && d.disconnected_at_ms
                        .is_some_and(|at| now_ms.saturating_sub(at) >= grace_ms)
            })
            .map(|d| d.id)
            .collect();
        ids.into_iter()
            .filter(|&id| self.end(id, EndReason::Disconnected))
            .collect()
    }

    /// End every display a closed connection owned immediately. Each session's
    /// Window Access ends once, with its last display.
    pub fn connection_closed(&mut self, connection: u64) -> Vec<DisplayId> {
        self.connection_disconnected(connection, 0);
        self.expire_disconnected(0, 0)
    }

    /// Whether another session's display, or a display no session uses,
    /// holds this window: in its records, or as a window of an app its
    /// session started that the user didn't make, take back or give to
    /// another session (ADR 0017). Window
    /// Access never reaches such a window. The session's own other
    /// displays don't count: moving a window between them is a Placement
    /// (ADR 0016).
    /// The Transit Display doesn't count: a window there is the user's
    /// (ADR 0031).
    pub fn owned_elsewhere(&self, id: DisplayId, target: WindowTarget) -> bool {
        self.list
            .iter()
            .filter(|d| d.id != id && !self.same_session(id, d.id))
            .filter(|d| self.transit.display != Some(d.id))
            // A display no session holds keeps no window from an agent: its
            // windows are the user's (ADR 0017).
            .filter(|d| !d.is_unheld())
            .any(|d| d.holds(target))
    }

    /// Whether `authority` lets one of the user's windows go onto display
    /// `id` now. Checked again when the window is claimed, so a revoke, a
    /// Takeover or the display ending in between wins.
    pub fn may_hand_over(
        &self,
        id: DisplayId,
        target: WindowTarget,
        authority: &Authority,
    ) -> Result<(), Refusal> {
        let d = self.get(id).ok_or(Refusal::Ended)?;
        if self
            .list
            .iter()
            .any(|d| d.handing_over.contains_key(&target.window_id))
        {
            return Err(Refusal::Busy);
        }
        if *authority == Authority::User {
            return Ok(());
        }
        if !d.is_live() {
            return Err(Refusal::Ended);
        }
        if d.takeover {
            return Err(Refusal::Takeover);
        }
        if self.owned_elsewhere(id, target) {
            return Err(Refusal::Elsewhere);
        }
        if *authority == Authority::Recover
            && self
                .access(id)
                .is_some_and(|a| a.excluded.contains(&target.window_id))
        {
            return Err(Refusal::Excluded);
        }
        if let Authority::Grant { bundle_id } = authority {
            let access = self.access(id).ok_or(Refusal::Ended)?;
            if access.excluded.contains(&target.window_id) {
                return Err(Refusal::Excluded);
            }
            if !access.covers(bundle_id.as_deref()) {
                return Err(Refusal::NotGranted);
            }
        }
        Ok(())
    }

    /// Of the user's windows of an app, front to back with their bundle
    /// ids, the one the session's grant may take now.
    pub fn grantable(
        &self,
        id: DisplayId,
        candidates: &[(WindowTarget, Option<String>)],
    ) -> Option<usize> {
        candidates.iter().position(|(target, bundle_id)| {
            let authority = Authority::Grant {
                bundle_id: bundle_id.clone(),
            };
            self.may_hand_over(id, *target, &authority).is_ok()
        })
    }

    /// Claim one of the user's windows as a Handover, if `authority` still
    /// allows it, in one step with the check, so a Take Back while it
    /// moves knows its home. The ticket remembers what the claim changed:
    /// `abandon_hand_over` puts it back if the move doesn't happen, and
    /// `commit_hand_over` finishes it once the window is there.
    pub fn hand_over(
        &mut self,
        id: DisplayId,
        target: WindowTarget,
        authority: &Authority,
        home: Option<Home>,
    ) -> Result<Ticket, Refusal> {
        self.may_hand_over(id, target, authority)?;
        // From the Transit Display: the home it had before (ADR 0031).
        let home = self.transit.home_of(target.window_id).cloned().or(home);
        let revokes = self.access(id).map_or(0, |a| a.revokes);
        let d = self.get_mut(id).ok_or(Refusal::Ended)?;
        let before = d.records.get(&target.window_id).cloned();
        let was_returned = d.returned.contains(&target.window_id);
        d.claim(target, Origin::HandedOver, home);
        d.handover_serial += 1;
        let serial = d.handover_serial;
        d.handing_over.insert(target.window_id, serial);
        self.publish_recorded_owners();
        Ok(Ticket {
            serial,
            target,
            authority: authority.clone(),
            revokes,
            before,
            was_returned,
        })
    }

    /// Whether the record is still the one this ticket made: a Take Back
    /// or another hand-over since replaced it.
    fn still_ours(&self, id: DisplayId, ticket: &Ticket) -> bool {
        self.get(id).is_some_and(|d| {
            d.handing_over.get(&ticket.target.window_id) == Some(&ticket.serial)
                && d.records
                    .get(&ticket.target.window_id)
                    .is_some_and(|r| r.target == ticket.target)
                && !self.returned_now(id, ticket)
        })
    }

    fn returned_now(&self, id: DisplayId, ticket: &Ticket) -> bool {
        self.get(id)
            .is_some_and(|d| d.returned.contains(&ticket.target.window_id))
    }

    /// Right before the window moves: whether the hand-over still stands.
    /// A Takeover, the display ending, the user taking the window back or,
    /// for a grant, a revoke since the claim all stop it; the caller then
    /// calls `abandon_hand_over`. Changes nothing.
    pub fn confirm_hand_over(
        &self,
        id: DisplayId,
        target: WindowTarget,
        ticket: &Ticket,
    ) -> Result<(), Refusal> {
        let d = self.get(id).ok_or(Refusal::Ended)?;
        if ticket.authority == Authority::User {
            return Ok(());
        }
        if !d.is_live() {
            return Err(Refusal::Ended);
        }
        if d.takeover {
            return Err(Refusal::Takeover);
        }
        if target != ticket.target || !self.still_ours(id, ticket) {
            return Err(Refusal::Excluded);
        }
        if let Authority::Grant { bundle_id } = &ticket.authority
            && self
                .access(id)
                .is_none_or(|a| a.revokes != ticket.revokes || !a.covers(bundle_id.as_deref()))
        {
            return Err(Refusal::NotGranted);
        }
        Ok(())
    }

    /// The window is on the display: the user's own Hand Over, or their
    /// word for it, brings it back under Window Access. `gave` names the
    /// window when the user gave it with Give, from the Viewer or the Help
    /// Card: that Handover also answers the display's open Help Request
    /// (ADR 0015). A Window Request's Hand Over, a drag or a window opened
    /// from a launcher (ADR 0007) passes None. False when a Take Back or
    /// another hand-over came first; that one stands.
    pub fn commit_hand_over(
        &mut self,
        id: DisplayId,
        ticket: &Ticket,
        gave: Option<NamedWindow>,
    ) -> bool {
        if !self.still_ours(id, ticket) {
            return false;
        }
        if let Some(d) = self.get_mut(id) {
            d.handing_over.remove(&ticket.target.window_id);
        }
        if matches!(ticket.authority, Authority::User | Authority::Once) {
            if let Some(access) = self.access_mut(id) {
                access.excluded.remove(&ticket.target.window_id);
            }
            // The user explicitly handed the window over again: clear stale
            // take-back marks on the session's other displays (live and Review)
            // too (#413).
            if let Some(key) = self
                .get(id)
                .and_then(|d| d.owner_session())
                .map(str::to_owned)
            {
                for d in &mut self.list {
                    if d.id != id && d.owner_session() == Some(key.as_str()) {
                        d.returned.remove(&ticket.target.window_id);
                        d.returned_records.remove(&ticket.target.window_id);
                    }
                }
            }
        }
        if let Some(window) = gave.filter(|_| ticket.authority == Authority::User) {
            self.user_gave(id, window);
        }
        // Off any display no session holds for good: a record it had there
        // would follow it when the user dismisses that display (ADR 0017).
        let window = ticket.target.window_id;
        for d in &mut self.list {
            if d.id != id && d.is_unheld() && self.transit.display != Some(d.id) {
                d.forget(window);
            }
        }
        // Off the Transit Display for good (ADR 0031).
        if self.transit.leave(window).is_some()
            && let Some(t) = self.transit.display
            && t != id
            && let Some(d) = self.get_mut(t)
        {
            d.forget(window);
        }
        self.publish_recorded_owners();
        true
    }

    /// The window left the Dock for the display: its home is the Dock at
    /// `frame`, whatever was read of it when it was claimed. Accessibility
    /// may have timed out then, and the way back must not follow that.
    pub fn note_docked(&mut self, id: DisplayId, ticket: &Ticket, frame: Rect) {
        if !self.still_ours(id, ticket) {
            return;
        }
        if let Some(r) = self
            .get_mut(id)
            .and_then(|d| d.records.get_mut(&ticket.target.window_id))
        {
            r.home = Some(Home::from_dock(frame));
        }
    }

    /// The handed-over window came from macOS Space `space`, not the
    /// display's (#413): it goes back there with its frame.
    pub fn note_space(&mut self, id: DisplayId, ticket: &Ticket, space: u64) {
        if !self.still_ours(id, ticket) {
            return;
        }
        if let Some(home) = self
            .get_mut(id)
            .and_then(|d| d.records.get_mut(&ticket.target.window_id))
            .and_then(|r| r.home.as_mut())
        {
            home.space = Some(space);
        }
    }

    /// The window didn't move: put back what the claim changed, unless a
    /// Take Back or another hand-over has replaced it since.
    pub fn abandon_hand_over(&mut self, id: DisplayId, ticket: &Ticket) {
        if !self.still_ours(id, ticket) {
            return;
        }
        let Some(d) = self.get_mut(id) else { return };
        let window = ticket.target.window_id;
        d.handing_over.remove(&window);
        match ticket.before.clone() {
            Some(record) => {
                d.records.insert(window, record);
                d.bump_record_serial(window);
            }
            None => d.forget(window),
        }
        if ticket.was_returned {
            d.returned.insert(window);
        }
        self.publish_recorded_owners();
    }

    /// Give a Handover back to the user on their word, as Take Back does.
    /// Only a window the user handed over: never one the agent opened or
    /// placed. Returns what the give-back changed, with the record's home.
    pub fn return_handover(
        &mut self,
        id: DisplayId,
        window: WindowId,
    ) -> Result<GivenBack, String> {
        let d = self
            .get_mut(id)
            .ok_or_else(|| "the display has ended".to_string())?;
        let record = d
            .records
            .get(&window)
            .filter(|r| r.origin == Origin::HandedOver)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "window {window} isn't a Handover on this display; only windows the user handed over go back this way"
                )
            })?;
        self.give_back(id, record.target)
            .ok_or_else(|| "the display has ended".to_string())
    }

    /// The user takes a window back from display `id`, as Take Back does:
    /// it leaves the records for good, and its app becomes the user's on
    /// every display of the session. No Window Access of the session covers
    /// the window again until the user says so for it.
    /// A Review Display counts too: its session's grant and live displays
    /// still hear of it while the session goes on (ADR 0016).
    pub fn give_back(&mut self, id: DisplayId, target: WindowTarget) -> Option<GivenBack> {
        let key = self.get(id)?.owner.as_ref().map(|o| o.session_key.clone());
        if let Some(key) = key {
            let live = self.of_session(&key);
            if !live.is_empty()
                && let Some(session) = self.sessions.get_mut(&key)
            {
                session.access.excluded.insert(target.window_id);
            }
            for other in live {
                if other != id
                    && let Some(d) = self.get_mut(other)
                    && d.started.remove(&target.pid)
                {
                    d.released.insert(target.pid);
                }
            }
        }
        let mut out = self.get_mut(id)?.give_back(target);
        // The user's again: no session takes a turn at it or gets it back
        // (ADR 0030).
        self.turns.forget(target.window_id);
        if self.transit.display == Some(id) {
            out.transit = self.transit.leave(target.window_id);
        }
        self.publish_recorded_owners();
        Some(out)
    }

    /// Whether a window off every Agent Display is display `id`'s to place:
    /// a stray of it or of another live display of its session, so a
    /// window an app the session started on one display opened on the
    /// user's screen goes onto whichever of its displays asks (ADR 0016).
    /// `recorded_elsewhere` is whether a display of another session, or
    /// one no session uses, records it.
    pub fn is_session_stray(
        &self,
        id: DisplayId,
        target: WindowTarget,
        recorded_elsewhere: bool,
        source: DisplayRole,
        held_on_source: bool,
    ) -> bool {
        let Some(d) = self.get(id) else {
            return false;
        };
        // Taken back on any display (live or Review) of the session, it is the
        // user's on all of them, even in an app the session started (#413).
        if self.returned_in_session(id, target.window_id) {
            return false;
        }
        let mut displays = vec![d];
        if let Some(key) = d.session() {
            displays.extend(
                self.of_session(key)
                    .into_iter()
                    .filter(|&o| o != id)
                    .filter_map(|o| self.get(o)),
            );
        }
        displays
            .iter()
            .any(|d| d.is_stray_from(target, recorded_elsewhere, source, held_on_source))
    }

    /// Move a window's record from display `from` to display `to`, both
    /// live displays of one session, as place_window moves it between them.
    /// The record keeps its origin, Disposition and home, so a Handover
    /// stays a Handover and still goes home. A window `from` never recorded
    /// becomes `to`'s as launched when `from`'s session started its app,
    /// placed otherwise. Returns what `undo_move` needs if the move fails.
    /// `on_from`: the window sits on `from`, so a Takeover there holds it.
    /// A stray `from` recorded sits on the user's screen instead. A window
    /// the user took back or made stays theirs either way.
    pub fn move_between(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        on_from: bool,
    ) -> Result<Moved, String> {
        if from == to || !self.same_session(from, to) {
            return Err(format!(
                "display {from} isn't another live display of this session"
            ));
        }
        let source = self.get(from).ok_or("the display has ended")?;
        let window = target.window_id;
        if self.users_window(from, to, window) {
            return Err(format!(
                "window {window} is the user's: they took it back or opened it themselves. Ask them to hand it over"
            ));
        }
        if on_from && source.takeover {
            return Err(format!(
                "the user is operating display {from}, where the window is. Call wait_for_control on it, or ask the user to hand it back"
            ));
        }
        if source.handing_over.contains_key(&target.window_id) {
            return Err(
                "the window is being handed over right now; wait for that placement to finish"
                    .into(),
            );
        }
        let launched = source.started.contains(&target.pid);
        let record = source.records.get(&target.window_id).cloned();
        let before_to = self
            .get(to)
            .and_then(|d| d.records.get(&target.window_id).cloned());
        let moved = record.clone().unwrap_or(Record {
            target,
            origin: if launched {
                Origin::Launched
            } else {
                Origin::Placed
            },
            disposition: None,
            home: None,
            left: false,
        });
        let from_lifetime = self.get(from).map_or(0, |d| d.lifetime);
        let to_lifetime = self.get(to).map_or(0, |d| d.lifetime);
        let mut from_serial = 0;
        if let Some(d) = self.get_mut(from) {
            d.forget(target.window_id);
            from_serial = d.record_serial(target.window_id).unwrap_or(0);
        }
        let mut to_serial = 0;
        if let Some(d) = self.get_mut(to) {
            // Placed on `to` now, wherever it had gone from `from`.
            d.records.insert(
                target.window_id,
                Record {
                    target,
                    left: false,
                    ..moved
                },
            );
            // Its own window again on this display (ADR 0017).
            d.given.remove(&target.window_id);
            to_serial = d.bump_record_serial(target.window_id);
        }
        self.turns.moved_within(target.window_id, from, to);
        self.publish_recorded_owners();
        Ok(Moved {
            from,
            to,
            from_lifetime,
            to_lifetime,
            from_serial,
            to_serial,
            target,
            record,
            before_to,
        })
    }

    /// Whether the user took window `window` back or made it, on `from`, `to`,
    /// or any other display (live or Review) of their session: then it is
    /// theirs, and no Placement moves it (#413).
    fn users_window(&self, from: DisplayId, to: DisplayId, window: WindowId) -> bool {
        self.returned_in_session(from, window)
            || self.returned_in_session(to, window)
            || [from, to].iter().any(|&d| {
                self.get(d).is_some_and(|d| {
                    d.user_made.contains(&window)
                        || d.owner_session().is_some_and(|key| {
                            self.list.iter().any(|o| {
                                o.owner_session() == Some(key) && o.user_made.contains(&window)
                            })
                        })
                })
            })
    }

    /// Of an app's windows on the session's other displays, in the order
    /// found, the first place_window may move onto display `to`: not one
    /// the user took back or made, nor one on a display the user is
    /// operating. None when every one is refused.
    pub fn first_movable(
        &self,
        to: DisplayId,
        found: &[(DisplayId, WindowTarget)],
    ) -> Option<(DisplayId, WindowTarget)> {
        found
            .iter()
            .find(|&&(from, target)| {
                self.same_session(from, to)
                    && !self.users_window(from, to, target.window_id)
                    && self.get(from).is_some_and(|d| !d.takeover)
            })
            .copied()
    }

    /// The window didn't reach display `to`: put both records back as they
    /// were, unless a Take Back or another Placement/Hand Over changed them
    /// since (#413).
    pub fn undo_move(&mut self, moved: Moved) {
        let window = moved.target.window_id;
        let to_same = self
            .get(moved.to)
            .is_some_and(|d| d.lifetime == moved.to_lifetime);
        let from_same = self
            .get(moved.from)
            .is_some_and(|d| d.lifetime == moved.from_lifetime);
        // Validate destination and global ownership FIRST: if another display
        // now owns or is handing over `window` (e.g. an onward transfer B->C),
        // or if a newer Hand Over/placement replaced our record on `to`, never
        // clobber `to` or resurrect `from` (#413).
        let owned_elsewhere = self.list.iter().any(|d| {
            d.id != moved.to
                && (d.records.contains_key(&window) || d.handing_over.contains_key(&window))
        });
        let replaced_on_to = to_same
            && self.get(moved.to).is_some_and(|d| {
                d.handing_over.contains_key(&window)
                    || d.given.contains(&window)
                    || (d.records.contains_key(&window)
                        && d.record_serial(window) != Some(moved.to_serial))
            });
        if owned_elsewhere || replaced_on_to {
            return;
        }
        // If any display (live or Review) of the session recorded a Take Back
        // meanwhile, the window is the user's and neither side gets its record
        // back (#413).
        let returned_any = (to_same && self.returned_in_session(moved.to, window))
            || (from_same && self.returned_in_session(moved.from, window));
        if returned_any {
            if to_same
                && let Some(d) = self.get_mut(moved.to)
                && !d.handing_over.contains_key(&window)
                && d.record_serial(window) == Some(moved.to_serial)
            {
                d.forget(window);
            }
            if from_same
                && let Some(d) = self.get_mut(moved.from)
                && !d.handing_over.contains_key(&window)
                && d.record_serial(window) == Some(moved.from_serial)
            {
                d.forget(window);
            }
            self.publish_recorded_owners();
            return;
        }
        // Without a session return, if `to` is still on `to_lifetime`, it must
        // still hold this move's exact record and serial (if forgotten or
        // transferred onward since, do not resurrect `from`).
        if to_same
            && self.get(moved.to).is_some_and(|d| {
                !d.records.contains_key(&window) || d.record_serial(window) != Some(moved.to_serial)
            })
        {
            return;
        }
        if to_same && let Some(d) = self.get_mut(moved.to) {
            match moved.before_to {
                Some(record) => {
                    d.records.insert(window, record);
                    d.bump_record_serial(window);
                }
                None => d.forget(window),
            }
        }
        if from_same
            && let Some(record) = moved.record
            && let Some(d) = self.get_mut(moved.from)
            && !d.handing_over.contains_key(&window)
            && !d.records.contains_key(&window)
            && d.record_serial(window) == Some(moved.from_serial)
        {
            d.records.insert(window, record);
            d.bump_record_serial(window);
        }
        if to_same && from_same {
            self.turns.moved_within(window, moved.to, moved.from);
        }
        self.publish_recorded_owners();
    }

    pub fn point(&mut self, id: DisplayId, x: f64, y: f64, click: bool) {
        if let Some(d) = self.get_mut(id) {
            let seq = d.pointer.map_or(0, |p| p.seq) + 1;
            d.pointer = Some(AgentPointer { x, y, click, seq });
        }
    }
}

// MARK: Where an app's windows are

/// The Agent Displays to point the user at when they bring an app to the
/// front: every one its windows are on, when it has a window and none is
/// on the user's screens (#51). Each entry is the Agent Display a window
/// is on, or None for a window on the user's screens. Empty otherwise.
pub fn only_on_agent_displays(windows: &[Option<DisplayId>]) -> Vec<DisplayId> {
    if windows.is_empty() || windows.iter().any(Option::is_none) {
        return Vec::new();
    }
    let mut ids: Vec<DisplayId> = windows.iter().flatten().copied().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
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

#[cfg(test)]
mod tests {

    #[test]
    fn a_recording_hears_only_apps_wholly_on_its_display() {
        let display = Rect::new(5000.0, 0.0, 1280.0, 800.0);
        let windows = [
            (10, Rect::new(5100.0, 100.0, 300.0, 400.0), true), // agent's Calculator
            (20, Rect::new(5200.0, 100.0, 600.0, 400.0), true), // a browser window here
            (20, Rect::new(100.0, 100.0, 800.0, 600.0), false), // and the user's, minimized
            (30, Rect::new(100.0, 100.0, 800.0, 600.0), true),  // the user's music app
            // A hidden window left over where the display now is.
            (40, Rect::new(5300.0, 200.0, 300.0, 300.0), false),
            (40, Rect::new(200.0, 200.0, 300.0, 300.0), true),
        ];
        let (heard, left_out) = heard_apps(&windows, &display);
        assert_eq!(heard.into_iter().collect::<Vec<_>>(), vec![10]);
        assert_eq!(left_out.into_iter().collect::<Vec<_>>(), vec![20]);
    }

    use super::Rect;

    #[test]
    fn kept_inside_moves_back_and_shrinks_only_when_needed() {
        let area = Rect::new(0.0, 0.0, 1280.0, 800.0);
        let inside = Rect::new(100.0, 100.0, 300.0, 200.0);
        assert_eq!(inside.kept_inside(&area), inside);
        // Calculator widening to Scientific past the right edge.
        let wide = Rect::new(797.0, 392.0, 674.0, 408.0);
        assert_eq!(
            wide.kept_inside(&area),
            Rect::new(606.0, 392.0, 674.0, 408.0)
        );
        let huge = Rect::new(-50.0, 10.0, 2000.0, 900.0);
        assert_eq!(huge.kept_inside(&area), area);
    }

    #[test]
    fn a_zoomed_window_is_kept_below_the_reserved_strip() {
        // Zoom fills the whole display, toolbar under the menu bar (#103).
        let area = usable_area(Rect::new(0.0, 0.0, 1280.0, 800.0), 24.0);
        let zoomed = Rect::new(0.0, 0.0, 1280.0, 800.0);
        assert_eq!(
            zoomed.kept_inside(&area),
            Rect::new(0.0, 24.0, 1280.0, 776.0)
        );
        let below = Rect::new(100.0, 200.0, 400.0, 300.0);
        assert_eq!(below.kept_inside(&area), below);
    }

    #[test]
    fn each_size_keeps_its_serial_so_its_arrangement_stays_stored() {
        let taken = |s: &[u32]| s.iter().copied().collect();
        let mut sizes = super::SerialSizes::default();
        let lease = |sizes: &mut super::SerialSizes, size, at, held: &[u32]| {
            let serial = sizes.serial_for(10_001, &taken(held), size);
            sizes.leased(serial, size, at);
            serial
        };
        // 1280, 1600, 1280, 1600, one at a time, as agents asked on
        // 2026-11-18: each size gets its serial and keeps it.
        let a = lease(&mut sizes, (1280, 800), 1, &[]);
        let b = lease(&mut sizes, (1600, 1000), 2, &[]);
        assert_eq!((a, b), (10_001, 10_002));
        assert_eq!(lease(&mut sizes, (1280, 800), 3, &[]), a);
        assert_eq!(lease(&mut sizes, (1600, 1000), 4, &[]), b);
        // Two of one size at once: the second takes a fresh serial.
        assert_eq!(lease(&mut sizes, (1280, 800), 5, &[a]), 10_003);
        // Once every slot has a size, a new size takes the one leased
        // longest ago.
        for (i, w) in (0..super::SIZE_SLOTS - 3).zip(2000u32..) {
            lease(&mut sizes, (w, 800), 10 + u64::from(i), &[]);
        }
        assert_eq!(lease(&mut sizes, (999, 999), 100, &[]), a);
        // A second display of a size held already takes no other size's
        // serial: one past the slots.
        let held = sizes.serial_for(10_001, &taken(&[a]), (999, 999));
        assert_eq!(held, 10_001 + super::SIZE_SLOTS);
        // Past the slots held at once: the lowest free, as before.
        let all: Vec<u32> = (10_001..10_001 + super::SIZE_SLOTS).collect();
        assert_eq!(
            lease(&mut sizes, (1280, 800), 101, &all),
            10_001 + super::SIZE_SLOTS
        );
        let back = super::SerialSizes::from_json(&sizes.to_json()).unwrap();
        assert_eq!(back, sizes);
        assert_eq!(
            super::SerialSizes::from_json(&serde_json::json!({"serials": [[1, 2]]})),
            None
        );
    }

    #[test]
    fn serials_fill_the_lowest_gap() {
        let taken = |s: &[u32]| s.iter().copied().collect();
        assert_eq!(super::lowest_free_serial(1, &taken(&[])), 1);
        assert_eq!(super::lowest_free_serial(1, &taken(&[1, 2, 4])), 3);
        // A test instance's range starts higher and ignores the user's.
        assert_eq!(
            super::lowest_free_serial(10_001, &taken(&[1, 10_001])),
            10_002
        );
    }

    use super::*;
    use crate::access::{Authority, Refusal};

    #[test]
    fn screenshots_fit_the_image_budget() {
        assert_eq!(shot_scale(DEFAULT_SIZE), 1.0);
        let s = shot_scale((2560.0, 1600.0));
        assert!(s < 1.0 && 2560.0 * s <= 1568.0 && 2560.0 * 1600.0 * s * s <= 1_150_000.0);
    }

    #[test]
    fn help_steps_are_short_and_few() {
        let steps = |s: &[&str]| help_steps(s.iter().map(|s| s.to_string()).collect());
        assert_eq!(
            steps(&[" Click the terminal ", "Type it"]).unwrap(),
            ["Click the terminal", "Type it"]
        );
        assert!(steps(&["a"; HELP_STEPS + 1]).is_err());
        assert!(steps(&["a", "  "]).is_err());
        assert!(steps(&[&"x".repeat(HELP_STEP_CHARS + 1)]).is_err());
    }

    fn owner(connection: u64) -> Option<Owner> {
        Some(Owner {
            session_key: "s".into(),
            client: "Codex".into(),
            title: "订机票".into(),
            connection,
        })
    }

    fn displays() -> Displays<()> {
        let mut d = Displays::default();
        d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner(1), ());
        d
    }

    #[test]
    fn a_same_session_spare_reclaim_takes_a_new_generation() {
        let mut d = displays();
        let old = d.live_generation(7).unwrap();
        assert!(d.is_same_live_display(7, old));
        d.end(7, EndReason::Finished);
        d.remove(7);
        d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner(1), ());
        let new = d.live_generation(7).unwrap();
        assert!(new > old);
        assert!(d.in_use_by(7, Some("s")));
        assert!(!d.is_same_live_display(7, old));
        assert!(d.is_same_live_display(7, new));
    }

    #[test]
    fn another_sessions_spare_reclaim_takes_a_new_generation() {
        let mut d = displays();
        let old = d.live_generation(7).unwrap();
        d.end(7, EndReason::Finished);
        d.remove(7);
        let other = Some(Owner {
            session_key: "t".into(),
            ..owner(2).unwrap()
        });
        d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, other, ());
        assert!(!d.is_same_live_display(7, old));
        assert_ne!(d.live_generation(7), Some(old));
    }

    #[test]
    fn an_ended_or_closed_display_has_no_live_generation() {
        for reason in [EndReason::Finished, EndReason::ClosedByUser] {
            let mut d = displays();
            let gen_ = d.live_generation(7).unwrap();
            d.end(7, reason);
            assert_eq!(d.live_generation(7), None);
            assert!(!d.is_same_live_display(7, gen_));
            d.remove(7);
            assert_eq!(d.live_generation(7), None);
        }
    }

    /// ADR 0031: a window on the Transit Display is the user's for
    /// another session, which gets it with the home it had before, and it
    /// leaves the Transit Display once it lands.
    #[test]
    fn a_session_takes_a_transit_window_with_its_original_home() {
        use crate::transit::InTransit;
        let mut d = displays();
        d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
        let target = WindowTarget {
            pid: 40,
            window_id: 70,
        };
        let home = Home {
            frame: Rect::new(10.0, 20.0, 600.0, 400.0),
            workspace: Some("3".into()),
            minimized: false,
            space: None,
        };
        d.claim_on(9, target, Origin::HandedOver, Some(home.clone()));
        d.transit.arrive(
            9,
            InTransit {
                target,
                home: Some(home.clone()),
                from_label: "Codex · 订机票".into(),
                since_ms: 0,
            },
        );
        assert!(!d.owned_elsewhere(7, target));
        let here = Home {
            frame: Rect::new(5000.0, 0.0, 600.0, 400.0),
            workspace: None,
            minimized: false,
            space: None,
        };
        let ticket = d
            .hand_over(
                7,
                target,
                &Authority::Mode(crate::autonomy::Mode::Auto),
                Some(here),
            )
            .unwrap();
        assert_eq!(d.get(7).unwrap().records[&70].home, Some(home));
        assert!(d.commit_hand_over(7, &ticket, None));
        assert!(!d.transit.holds(70));
        assert!(!d.get(9).unwrap().records.contains_key(&70));
        assert!(d.transit.closes());
    }

    #[test]
    fn adopted_windows_follow_the_origin_of_their_app_on_that_display() {
        let at = |pid, window_id| WindowTarget { pid, window_id };
        let mut d = displays();
        d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
        d.add(8, "Agent Screen 3".into(), DEFAULT_SIZE, None, ());
        d.claim_on(9, at(1, 10), Origin::HandedOver, None);
        d.claim_on(9, at(2, 20), Origin::Launched, None);
        d.claim_on(9, at(3, 30), Origin::HandedOver, None);
        d.claim_on(9, at(3, 31), Origin::Launched, None);
        d.claim_on(8, at(5, 50), Origin::HandedOver, None);
        // Transferred `started` PID from an ended sibling display keeps Launched
        // even when only a HandedOver record is on this display.
        d.claim_on(9, at(6, 60), Origin::HandedOver, None);
        d.get_mut(9).unwrap().started.insert(6);
        assert_eq!(d.adopted_origin(9, 1), Origin::HandedOver);
        assert_eq!(d.adopted_origin(9, 2), Origin::Launched);
        assert_eq!(d.adopted_origin(9, 3), Origin::Launched);
        assert_eq!(d.adopted_origin(9, 4), Origin::Launched);
        assert_eq!(d.adopted_origin(9, 5), Origin::Launched);
        assert_eq!(d.adopted_origin(8, 5), Origin::HandedOver);
        assert_eq!(d.adopted_origin(9, 6), Origin::Launched);
        assert_eq!(d.adopted_origin(999, 1), Origin::Launched);
        d.remove(9);
        d.remove(8);
    }

    /// ADR 0031: Take Back from the Transit Display leaves it, and a
    /// window that couldn't leave waits there again.
    #[test]
    fn a_failed_take_back_keeps_the_window_in_transit() {
        use crate::transit::InTransit;
        let mut d = displays();
        d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
        let target = WindowTarget {
            pid: 40,
            window_id: 70,
        };
        d.claim_on(9, target, Origin::HandedOver, None);
        d.transit.arrive(
            9,
            InTransit {
                target,
                home: None,
                from_label: String::new(),
                since_ms: 0,
            },
        );
        let given = d.give_back(9, target).unwrap();
        assert!(!d.transit.holds(70));
        assert!(d.give_back_failed_on(9, given));
        assert!(d.transit.holds(70));
        d.remove(9);
        assert_eq!(d.transit.display, None);
        assert_eq!(d.transit.count(), 0);
    }

    #[test]
    fn an_overlapping_borrow_returning_leaves_the_keyboard_borrowed() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        display.borrow_keyboard();
        // A second call, refused by the session's input lock, returns
        // while the first still types.
        display.borrow_keyboard();
        display.return_keyboard();
        assert!(display.keyboard_borrowed());
        display.return_keyboard();
        assert!(!display.keyboard_borrowed());
        display.return_keyboard();
        assert!(!display.keyboard_borrowed());
    }

    #[test]
    fn label_and_session_lookup() {
        let d = displays();
        assert_eq!(d.get(7).unwrap().label(), "Codex · 订机票");
        assert_eq!(d.for_session("s").map(|d| d.id), Some(7));
    }

    #[test]
    fn an_app_whose_windows_are_all_on_agent_displays_points_there() {
        assert_eq!(only_on_agent_displays(&[Some(7)]), vec![7]);
        assert_eq!(
            only_on_agent_displays(&[Some(9), Some(7), Some(9)]),
            vec![7, 9],
            "every display, once each"
        );
    }

    #[test]
    fn an_app_with_a_window_on_the_users_screen_needs_no_pointer() {
        assert!(only_on_agent_displays(&[Some(7), None]).is_empty());
        assert!(only_on_agent_displays(&[None]).is_empty());
        assert!(
            only_on_agent_displays(&[]).is_empty(),
            "no window: nothing to point at"
        );
    }

    #[test]
    fn a_repeated_request_keeps_waiting_for_the_answer() {
        let mut d = displays();
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
        let Wait::Later(mut first) = d.wait_for_control(7) else {
            panic!("should wait")
        };
        assert_eq!(
            d.request_control(7, "继续".into()),
            ControlAsk::AlreadyAsked
        );
        let Wait::Later(mut second) = d.wait_for_control(7) else {
            panic!("still waits")
        };
        assert_eq!(first.try_recv(), Ok(None), "no answer yet");
        assert!(
            !d.end_takeover(7).is_empty(),
            "the Viewer's button, or chat"
        );
        assert_eq!(
            first.try_recv().unwrap(),
            Some(crate::request::Woken::of(
                Some(crate::request::Kind::Control),
                crate::request::Resolution::HandedBack
            ))
        );
        assert_eq!(
            second.try_recv().unwrap(),
            Some(crate::request::Woken::of(
                Some(crate::request::Kind::Control),
                crate::request::Resolution::HandedBack
            ))
        );
    }

    #[test]
    fn a_control_request_ends_with_the_takeover_or_its_withdrawal() {
        let mut d = displays();
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
        assert!(d.withdraw_control_request(7));
        assert!(
            d.get(7).unwrap().takeover,
            "withdrawing doesn't end the Takeover"
        );
        assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
        assert!(!d.end_takeover(7).is_empty());
        assert!(
            !d.get(7)
                .unwrap()
                .requests
                .is_open(crate::request::Kind::Control)
        );
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
        d.end(7, EndReason::Finished);
        assert!(
            !d.get(7)
                .unwrap()
                .requests
                .is_open(crate::request::Kind::Control)
        );
    }

    /// Claim and confirm, as place_window does around the move.
    fn over(
        d: &mut Displays<()>,
        id: DisplayId,
        target: WindowTarget,
        authority: &Authority,
    ) -> Result<(), Refusal> {
        let ticket = d.hand_over(id, target, authority, None)?;
        d.confirm_hand_over(id, target, &ticket)?;
        assert!(d.commit_hand_over(id, &ticket, None));
        Ok(())
    }

    #[test]
    fn what_happens_between_the_claim_and_the_move_wins() {
        let mut d = displays();
        grant_safari(&mut d);
        // A revoke, even with the app granted again after it.
        let ticket = d.hand_over(7, users(1), &safari(), None).unwrap();
        d.access_mut(7).unwrap().revoke(None).unwrap();
        grant_safari(&mut d);
        assert_eq!(
            d.confirm_hand_over(7, users(1), &ticket),
            Err(Refusal::NotGranted)
        );
        d.abandon_hand_over(7, &ticket);
        assert!(d.get(7).unwrap().records.is_empty(), "no record left");
        // A Takeover.
        let ticket = d.hand_over(7, users(1), &safari(), None).unwrap();
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(
            d.confirm_hand_over(7, users(1), &ticket),
            Err(Refusal::Takeover)
        );
        d.abandon_hand_over(7, &ticket);
        assert!(!d.end_takeover(7).is_empty());
        // The user taking it back.
        let ticket = d.hand_over(7, users(2), &Authority::Once, None).unwrap();
        d.give_back(7, users(2)).unwrap();
        assert_eq!(
            d.confirm_hand_over(7, users(2), &ticket),
            Err(Refusal::Excluded)
        );
        assert!(
            d.access(7).unwrap().excluded.contains(&2),
            "their word doesn't outlast their own Take Back"
        );
        // The display ending.
        let ticket = d.hand_over(7, users(3), &Authority::Once, None).unwrap();
        d.end(7, EndReason::Disconnected);
        assert_eq!(
            d.confirm_hand_over(7, users(3), &ticket),
            Err(Refusal::Ended)
        );
    }

    #[test]
    fn a_hand_over_that_never_moved_keeps_the_exclusion() {
        let mut d = displays();
        d.give_back(7, users(1)).unwrap();
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(d.access(7).unwrap().excluded.contains(&1));
        assert!(!d.begin_takeover(7).is_empty());
        assert!(d.confirm_hand_over(7, users(1), &ticket).is_err());
        d.abandon_hand_over(7, &ticket);
        assert!(d.access(7).unwrap().excluded.contains(&1));
    }

    fn users(window: WindowId) -> WindowTarget {
        WindowTarget {
            pid: 60,
            window_id: window,
        }
    }

    fn safari() -> Authority {
        Authority::Grant {
            bundle_id: Some("com.apple.Safari".into()),
        }
    }

    fn grant_safari(d: &mut Displays<()>) {
        d.access_mut(7).unwrap().grant_apps([crate::access::AppId {
            bundle_id: "com.apple.Safari".into(),
            name: "Safari".into(),
        }]);
    }

    #[test]
    fn a_grant_hands_over_only_the_apps_it_names() {
        let mut d = displays();
        assert_eq!(
            over(&mut d, 7, users(1), &safari()),
            Err(Refusal::NotGranted)
        );
        grant_safari(&mut d);
        assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
        assert_eq!(d.get(7).unwrap().records[&1].origin, Origin::HandedOver);
        let notes = Authority::Grant {
            bundle_id: Some("com.apple.Notes".into()),
        };
        assert_eq!(over(&mut d, 7, users(2), &notes), Err(Refusal::NotGranted));
        assert_eq!(
            over(&mut d, 7, users(2), &Authority::Once),
            Ok(()),
            "the user's word for one window needs no grant"
        );
    }

    #[test]
    fn a_takeover_pauses_window_access_until_handed_back() {
        let mut d = displays();
        grant_safari(&mut d);
        assert!(!d.begin_takeover(7).is_empty());
        assert!(d.get(7).unwrap().access_paused());
        for authority in [safari(), Authority::Once] {
            assert_eq!(
                over(&mut d, 7, users(1), &authority),
                Err(Refusal::Takeover)
            );
        }
        assert!(d.get(7).unwrap().records.is_empty());
        assert!(!d.end_takeover(7).is_empty());
        assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
    }

    #[test]
    fn a_revoke_between_asking_and_claiming_wins() {
        let mut d = displays();
        grant_safari(&mut d);
        assert_eq!(d.may_hand_over(7, users(1), &safari()), Ok(()));
        d.access_mut(7).unwrap().revoke(None).unwrap();
        assert_eq!(
            over(&mut d, 7, users(1), &safari()),
            Err(Refusal::NotGranted)
        );
        assert!(d.get(7).unwrap().records.is_empty());
    }

    #[test]
    fn window_access_ends_with_the_display() {
        for reason in [
            EndReason::Finished,
            EndReason::Disconnected,
            EndReason::ClosedByUser,
        ] {
            let mut d = displays();
            grant_safari(&mut d);
            d.access_mut(7).unwrap().excluded.insert(3);
            assert!(d.end(7, reason));
            assert_eq!(d.access(7), None, "a Review Display has none");
            let access = &d.sessions.get("s").unwrap().access;
            assert_eq!(access.scope, None, "{reason:?}");
            assert!(access.excluded.is_empty() && access.last.is_none());
            assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Ended));
            assert_eq!(
                over(&mut d, 7, users(1), &Authority::Once),
                Err(Refusal::Ended)
            );
        }
        // A display that comes back as a spare starts with none.
        let mut d = displays();
        grant_safari(&mut d);
        d.connection_closed(1);
        d.remove(7);
        d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner(2), ());
        let access = d.access(7).unwrap();
        assert_eq!(access.scope, None);
        assert!(access.excluded.is_empty() && access.last.is_none());
    }

    #[test]
    fn a_window_taken_back_leaves_the_grant_until_the_user_says_so() {
        let mut d = displays();
        d.access_mut(7).unwrap().grant_all();
        assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
        d.give_back(7, users(1)).unwrap();
        assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Excluded));
        // Granting all apps again, or the app, doesn't undo it.
        d.access_mut(7).unwrap().revoke(None).unwrap();
        d.access_mut(7).unwrap().grant_all();
        grant_safari(&mut d);
        assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Excluded));
        // Another window of the app is still covered.
        assert_eq!(over(&mut d, 7, users(2), &safari()), Ok(()));
        // The user's word for that window brings it back.
        assert_eq!(over(&mut d, 7, users(1), &Authority::Once), Ok(()));
        assert!(!d.access(7).unwrap().excluded.contains(&1));
        d.give_back(7, users(1)).unwrap();
        // So does their own Hand Over.
        assert_eq!(over(&mut d, 7, users(1), &Authority::User), Ok(()));
        assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
    }

    #[test]
    fn a_home_from_another_space_goes_back_to_that_space() {
        let home = |workspace: Option<&str>, minimized: bool, space: Option<u64>| Home {
            frame: Rect::new(10.0, 20.0, 600.0, 400.0),
            workspace: workspace.map(String::from),
            minimized,
            space,
        };
        assert_eq!(
            home(None, false, Some(4)).space_to_restore(&[3, 4]),
            Some(4)
        );
        // A desktop the user since removed, or a fullscreen Space.
        assert_eq!(home(None, false, Some(9)).space_to_restore(&[3, 4]), None);
        // AeroSpace files it; the Dock takes it; or it never left its Space.
        assert_eq!(home(Some("2"), false, Some(4)).space_to_restore(&[4]), None);
        assert_eq!(home(None, true, Some(4)).space_to_restore(&[4]), None);
        assert_eq!(home(None, false, None).space_to_restore(&[4]), None);
        assert_eq!(Home::from_dock(Rect::new(0.0, 0.0, 1.0, 1.0)).space, None);
    }

    #[test]
    fn a_handover_from_another_space_keeps_that_space_in_its_home() {
        let mut d = displays();
        let home = Home {
            frame: Rect::new(10.0, 20.0, 600.0, 400.0),
            workspace: None,
            minimized: false,
            space: None,
        };
        let ticket = d
            .hand_over(7, users(1), &Authority::Recover, Some(home.clone()))
            .unwrap();
        d.confirm_hand_over(7, users(1), &ticket).unwrap();
        d.note_space(7, &ticket, 42);
        assert!(d.commit_hand_over(7, &ticket, None));
        let record = &d.get(7).unwrap().records[&1];
        assert_eq!(record.origin, Origin::HandedOver);
        assert_eq!(record.home.as_ref().and_then(|h| h.space), Some(42));
    }

    #[test]
    fn a_recovery_needs_no_grant_but_never_takes_a_window_taken_back() {
        let mut d = displays();
        // No grant at all: a window off the user's screen comes over (#413).
        assert_eq!(over(&mut d, 7, users(1), &Authority::Recover), Ok(()));
        d.give_back(7, users(1)).unwrap();
        // Taken back, it stays with the user, and recovering it doesn't
        // clear the mark.
        assert_eq!(
            over(&mut d, 7, users(1), &Authority::Recover),
            Err(Refusal::Excluded)
        );
        assert!(d.access(7).unwrap().excluded.contains(&1));
        assert_eq!(over(&mut d, 7, users(2), &Authority::Recover), Ok(()));
        assert_eq!(Authority::Recover.name(false), "recover");
    }

    #[test]
    fn window_access_never_reaches_another_displays_windows() {
        let mut d = displays();
        d.add(
            8,
            "Agent Screen 2".into(),
            DEFAULT_SIZE,
            Some(Owner {
                session_key: "other".into(),
                client: "Claude Code".into(),
                title: "别的".into(),
                connection: 2,
            }),
            (),
        );
        d.access_mut(7).unwrap().grant_all();
        let other = d.get_mut(8).unwrap();
        other.claim(users(1), Origin::HandedOver, None);
        other.started.insert(70);
        let launched = WindowTarget {
            pid: 70,
            window_id: 5,
        };
        for target in [users(1), launched] {
            for authority in [safari(), Authority::Once] {
                assert_eq!(over(&mut d, 7, target, &authority), Err(Refusal::Elsewhere));
            }
        }
        // Still held once that display waits for review.
        d.end(8, EndReason::Finished);
        assert_eq!(
            over(&mut d, 7, users(1), &safari()),
            Err(Refusal::Elsewhere)
        );
        // A window the user made in that app is theirs to give.
        d.get_mut(8).unwrap().user_made.insert(6);
        let made = WindowTarget {
            pid: 70,
            window_id: 6,
        };
        assert_eq!(over(&mut d, 7, made, &safari()), Ok(()));
    }

    #[test]
    fn a_modes_take_is_refused_in_a_takeover_and_elsewhere_and_is_a_handover() {
        use crate::autonomy::Mode;
        for mode in [Mode::Auto, Mode::Yolo] {
            let authority = Authority::Mode(mode);
            let mut d = displays();
            // No Window Access needed.
            assert_eq!(d.may_hand_over(7, users(1), &authority), Ok(()));
            assert!(!d.begin_takeover(7).is_empty());
            assert_eq!(
                over(&mut d, 7, users(1), &authority),
                Err(Refusal::Takeover)
            );
            assert!(!d.end_takeover(7).is_empty());
            d.add(
                8,
                "Agent Screen 2".into(),
                DEFAULT_SIZE,
                Some(Owner {
                    session_key: "other".into(),
                    client: "Claude Code".into(),
                    title: "别的".into(),
                    connection: 2,
                }),
                (),
            );
            d.get_mut(8)
                .unwrap()
                .claim(users(2), Origin::HandedOver, None);
            assert_eq!(
                over(&mut d, 7, users(2), &authority),
                Err(Refusal::Elsewhere)
            );
            let home = Home {
                frame: Rect::new(10.0, 20.0, 300.0, 200.0),
                workspace: None,
                minimized: false,
                space: None,
            };
            let ticket = d
                .hand_over(7, users(1), &authority, Some(home.clone()))
                .unwrap();
            assert_eq!(d.confirm_hand_over(7, users(1), &ticket), Ok(()));
            assert!(d.commit_hand_over(7, &ticket, None));
            assert_eq!(d.get(7).unwrap().handovers(), vec![users(1)]);
            assert_eq!(d.return_handover(7, 1).unwrap().home(), Some(home));
            assert_eq!(authority.name(false), "mode");
        }
    }

    #[test]
    fn only_a_handover_goes_back_on_the_users_word() {
        let mut d = displays();
        let home = Home {
            frame: Rect::new(10.0, 20.0, 300.0, 200.0),
            workspace: Some("2".into()),
            minimized: false,
            space: None,
        };
        assert_eq!(
            d.hand_over(7, users(1), &Authority::Once, Some(home.clone()))
                .map(|_| ()),
            Ok(())
        );
        let display = d.get_mut(7).unwrap();
        display.claim(
            WindowTarget {
                pid: 5,
                window_id: 2,
            },
            Origin::Launched,
            None,
        );
        display.claim(
            WindowTarget {
                pid: 6,
                window_id: 3,
            },
            Origin::Placed,
            None,
        );
        assert_eq!(display.handovers(), vec![users(1)]);
        assert!(d.return_handover(7, 2).is_err(), "the agent's own window");
        assert!(d.return_handover(7, 3).is_err(), "a placed window");
        assert!(d.get(7).unwrap().records.contains_key(&2));
        let given = d.return_handover(7, 1).unwrap();
        assert_eq!(given.home(), Some(home));
        let display = d.get(7).unwrap();
        assert!(display.handovers().is_empty());
        assert!(
            d.access(7).unwrap().excluded.contains(&1),
            "as after Take Back"
        );
        assert!(d.return_handover(7, 1).is_err(), "already back");
    }

    #[test]
    fn handovers_go_back_when_the_agent_ends_its_display() {
        for reason in [EndReason::Finished, EndReason::Disconnected] {
            let mut d = displays();
            assert!(d.hand_over(7, users(1), &Authority::Once, None).is_ok());
            let launched = WindowTarget {
                pid: 5,
                window_id: 2,
            };
            d.get_mut(7)
                .unwrap()
                .claim(launched, Origin::Launched, None);
            assert!(d.handovers_at_end(7).is_empty(), "still live");
            assert!(d.end(7, reason));
            assert_eq!(d.handovers_at_end(7), vec![users(1)], "{reason:?}");
            d.give_back(7, users(1)).unwrap();
            let display = d.get(7).unwrap();
            assert!(display.handovers().is_empty());
            assert!(
                display.records.contains_key(&2),
                "the agent's window stays for review"
            );
            assert!(d.handovers_at_end(7).is_empty(), "given back once");
        }
    }

    #[test]
    fn the_dismissal_returns_handovers_when_the_user_closes_the_display() {
        let mut d = displays();
        assert!(d.hand_over(7, users(1), &Authority::Once, None).is_ok());
        assert!(d.end(7, EndReason::ClosedByUser));
        assert!(d.handovers_at_end(7).is_empty());
        assert_eq!(d.get(7).unwrap().handovers(), vec![users(1)]);
    }

    #[test]
    fn a_window_that_couldnt_leave_shows_again_for_another_try() {
        let mut d = displays();
        let home = Home {
            frame: Rect::new(10.0, 20.0, 300.0, 200.0),
            workspace: Some("2".into()),
            minimized: false,
            space: None,
        };
        assert!(
            d.hand_over(7, users(1), &Authority::Once, Some(home.clone()))
                .is_ok()
        );
        let given = d.return_handover(7, 1).unwrap();
        let display = d.get_mut(7).unwrap();
        assert!(display.give_back_failed(given));
        assert_eq!(display.handovers(), vec![users(1)]);
        assert_eq!(display.records[&1].home, Some(home.clone()));
        assert!(!display.returned.contains(&1));
        // The user's word stands: no grant covers the window again.
        assert!(d.access(7).unwrap().excluded.contains(&1));
        // The second try goes home the same way.
        assert_eq!(d.return_handover(7, 1).unwrap().home(), Some(home));

        // An app the agent started stays the user's.
        let launched = WindowTarget {
            pid: 5,
            window_id: 2,
        };
        let display = d.get_mut(7).unwrap();
        display.started.insert(5);
        display.claim(launched, Origin::Launched, None);
        let given = display.give_back(launched);
        assert!(display.give_back_failed(given));
        assert_eq!(display.records[&2].origin, Origin::Launched);
        assert!(display.released.contains(&5) && !display.started.contains(&5));
    }

    #[test]
    fn a_failed_give_back_leaves_later_choices_alone() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        display.claim(users(1), Origin::Placed, None);
        let given = display.give_back(users(1));
        // Placed again before the failure came in.
        display.claim(users(1), Origin::HandedOver, None);
        assert!(!display.give_back_failed(given));
        assert_eq!(display.records[&1].origin, Origin::HandedOver);

        // A window the user had taken back already stays theirs.
        let display = d.get_mut(7).unwrap();
        display.give_back(users(3));
        let given = display.give_back(users(3));
        assert!(!display.give_back_failed(given));
        assert!(display.returned.contains(&3) && !display.records.contains_key(&3));
    }

    #[test]
    fn only_the_latest_give_back_can_put_a_record_back() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        display.claim(users(1), Origin::Placed, None);
        let first = display.give_back(users(1));
        // Handed over again and taken back again before the first move
        // home came to an end.
        display.claim(users(1), Origin::HandedOver, None);
        let second = display.give_back(users(1));
        assert!(!display.give_back_failed(first), "an outdated record");
        assert!(display.returned.contains(&1) && !display.records.contains_key(&1));
        // The second move home is the one that counts.
        assert!(display.give_back_failed(second));
        assert_eq!(display.records[&1].origin, Origin::HandedOver);
    }

    #[test]
    fn a_failed_move_leaves_what_the_user_took_back_as_it_was() {
        let mut d = displays();
        let launched = WindowTarget {
            pid: 5,
            window_id: 1,
        };
        let display = d.get_mut(7).unwrap();
        display.started.insert(5);
        display.claim(launched, Origin::Launched, None);
        d.give_back(7, launched);
        let display = d.get(7).unwrap();
        let before = (
            display.returned.clone(),
            d.access(7).unwrap().excluded.clone(),
            display.released.clone(),
        );
        let ticket = d.hand_over(7, launched, &Authority::Once, None).unwrap();
        assert!(d.confirm_hand_over(7, launched, &ticket).is_ok());
        // The OS move fails.
        d.abandon_hand_over(7, &ticket);
        let display = d.get(7).unwrap();
        assert_eq!(
            (
                display.returned.clone(),
                d.access(7).unwrap().excluded.clone(),
                display.released.clone()
            ),
            before
        );
        assert!(!display.records.contains_key(&1));
        assert!(!display.is_stray(launched, false), "still the user's");
    }

    #[test]
    fn a_window_has_only_one_pending_handover() {
        let mut d = displays();
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(matches!(
            d.hand_over(7, users(1), &Authority::User, None),
            Err(Refusal::Busy)
        ));
        d.abandon_hand_over(7, &ticket);
        assert!(d.hand_over(7, users(1), &Authority::Once, None).is_ok());
    }

    #[test]
    fn a_pending_handover_blocks_every_display() {
        let mut d = displays();
        d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, owner(2), ());
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        for authority in [Authority::User, Authority::Once, safari()] {
            assert!(matches!(
                d.hand_over(8, users(1), &authority, None),
                Err(Refusal::Busy)
            ));
        }
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        d.abandon_hand_over(7, &ticket);
        assert!(d.hand_over(8, users(1), &Authority::User, None).is_ok());
    }

    #[test]
    fn a_disposition_change_does_not_cancel_the_handover() {
        let mut d = displays();
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        d.get_mut(7)
            .unwrap()
            .set_disposition(users(1), Disposition::Keep);
        assert!(d.commit_hand_over(7, &ticket, None));
        assert_eq!(
            d.get(7).unwrap().records[&1].disposition,
            Some(Disposition::Keep)
        );
    }

    #[test]
    fn an_old_failure_does_not_remove_a_new_identical_handover() {
        let mut d = displays();
        let old = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(d.commit_hand_over(7, &old, None));
        let new = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(d.commit_hand_over(7, &new, None));
        d.abandon_hand_over(7, &old);
        assert!(d.get(7).unwrap().records.contains_key(&1));
    }

    #[test]
    fn a_failed_move_keeps_an_earlier_record_and_its_home() {
        let mut d = displays();
        let home = Home {
            frame: Rect::new(1.0, 2.0, 3.0, 4.0),
            workspace: None,
            minimized: false,
            space: None,
        };
        let placed = WindowTarget {
            pid: 6,
            window_id: 4,
        };
        d.get_mut(7)
            .unwrap()
            .claim(placed, Origin::Placed, Some(home.clone()));
        d.access_mut(7).unwrap().grant_all();
        let ticket = d.hand_over(7, placed, &safari(), None).unwrap();
        assert!(d.confirm_hand_over(7, placed, &ticket).is_ok());
        d.abandon_hand_over(7, &ticket);
        let record = &d.get(7).unwrap().records[&4];
        assert_eq!(
            (record.origin, record.home.clone()),
            (Origin::Placed, Some(home))
        );
    }

    #[test]
    fn a_take_back_during_the_move_outlasts_the_failure() {
        let mut d = displays();
        d.access_mut(7).unwrap().grant_all();
        let ticket = d.hand_over(7, users(1), &safari(), None).unwrap();
        assert!(d.confirm_hand_over(7, users(1), &ticket).is_ok());
        d.give_back(7, users(1)).unwrap();
        d.abandon_hand_over(7, &ticket);
        let display = d.get(7).unwrap();
        assert!(display.returned.contains(&1) && d.access(7).unwrap().excluded.contains(&1));
        assert!(!display.records.contains_key(&1));
    }

    #[test]
    fn a_grant_by_app_skips_the_window_the_user_just_took_back() {
        let mut d = displays();
        grant_safari(&mut d);
        let candidates = |ids: &[WindowId]| -> Vec<(WindowTarget, Option<String>)> {
            ids.iter()
                .map(|&w| (users(w), Some("com.apple.Safari".to_string())))
                .collect()
        };
        assert_eq!(d.grantable(7, &candidates(&[1, 2])), Some(0));
        d.give_back(7, users(1)).unwrap();
        assert_eq!(
            d.grantable(7, &candidates(&[1, 2])),
            Some(1),
            "the front window was taken back; the next is covered"
        );
        assert_eq!(d.grantable(7, &candidates(&[1])), None, "ask instead");
        assert_eq!(d.grantable(7, &[]), None);
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(d.grantable(7, &candidates(&[1, 2])), None, "paused");
    }

    #[test]
    fn only_a_hand_over_that_landed_commits() {
        let mut d = displays();
        d.give_back(7, users(1)).unwrap();
        // A Takeover after the claim: no commit, so the caller keeps the
        // app's returning catch and the exclusion stays.
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(!d.begin_takeover(7).is_empty());
        assert!(d.confirm_hand_over(7, users(1), &ticket).is_err());
        d.abandon_hand_over(7, &ticket);
        assert!(!d.commit_hand_over(7, &ticket, None));
        assert!(d.access(7).unwrap().excluded.contains(&1));
        assert!(!d.end_takeover(7).is_empty());
        // Taken back after the move: the Take Back stands.
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(d.confirm_hand_over(7, users(1), &ticket).is_ok());
        d.give_back(7, users(1)).unwrap();
        assert!(!d.commit_hand_over(7, &ticket, None));
        assert!(d.access(7).unwrap().excluded.contains(&1));
        // Landed: their word for it lifts the exclusion.
        let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
        assert!(d.confirm_hand_over(7, users(1), &ticket).is_ok());
        assert!(d.commit_hand_over(7, &ticket, None));
        assert!(!d.access(7).unwrap().excluded.contains(&1));
    }

    #[test]
    fn a_window_brought_out_of_the_dock_goes_back_to_it_whatever_was_read() {
        let frame = Rect::new(40.0, 50.0, 600.0, 400.0);
        let dock = Home::from_dock(frame);
        assert!(dock.minimized);
        assert_eq!(dock.frame, frame);
        assert_eq!(dock.workspace, None);
        let mut d = displays();
        // Accessibility timed out: the claim recorded it as not minimized.
        let read = Home {
            frame: Rect::new(1.0, 2.0, 3.0, 4.0),
            workspace: Some("1".into()),
            minimized: false,
            space: None,
        };
        let ticket = d
            .hand_over(7, users(1), &Authority::Once, Some(read))
            .unwrap();
        d.note_docked(7, &ticket, frame);
        assert!(d.commit_hand_over(7, &ticket, None));
        let home = d.get(7).unwrap().records[&1].home.clone();
        assert_eq!(home, Some(dock));
    }

    #[test]
    fn withdrawing_help_frees_waiters() {
        let mut d = displays();
        assert!(!d.withdraw_help(7), "nothing to withdraw");
        assert!(d.request_help(7, "登录".into(), Vec::new(), true).is_some());
        let Wait::Later(mut rx) = d.wait_for_control(7) else {
            panic!("should wait")
        };
        assert!(d.withdraw_help(7));
        assert_eq!(
            rx.try_recv().unwrap().map(|w| w.resolution),
            Some(crate::request::Resolution::Withdrawn)
        );
    }

    #[test]
    fn a_display_is_in_use_by_its_session_until_it_ends_and_not_under_a_reused_id() {
        let mut d = displays();
        assert!(d.in_use_by(7, Some("s")));
        assert!(!d.in_use_by(7, Some("t")), "another session's call");
        assert!(!d.in_use_by(7, None));
        assert!(!d.in_use_by(8, Some("s")), "never there");
        assert!(d.end(7, EndReason::Finished));
        assert!(!d.in_use_by(7, Some("s")), "ended, a Review Display");
        assert!(!d.in_use_by(7, None), "ended: no session uses it");
        d.remove(7);
        assert!(!d.in_use_by(7, Some("s")), "closed");
        // It closed empty and stayed connected as a Spare: the next
        // session's display has its id.
        let next = Owner {
            session_key: "t".into(),
            client: "Codex".into(),
            title: "Next".into(),
            connection: 2,
        };
        d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, Some(next), ());
        assert!(!d.in_use_by(7, Some("s")), "the earlier session's call");
        assert!(d.in_use_by(7, Some("t")));
        // A display the user made in Peek has no session.
        d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
        assert!(d.in_use_by(9, None));
        assert!(!d.in_use_by(9, Some("s")));
    }

    #[test]
    fn the_user_operates_a_live_or_manual_display() {
        let mut d = displays();
        assert!(d.get(7).unwrap().user_operable());
        d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
        assert!(d.get(9).unwrap().user_operable());
    }

    #[test]
    fn the_user_keeps_using_the_windows_of_an_ended_display() {
        for reason in [
            EndReason::Finished,
            EndReason::ClosedByUser,
            EndReason::Disconnected,
        ] {
            let mut d = displays();
            assert!(d.end(7, reason));
            let display = d.get(7).unwrap();
            assert!(
                display.user_operable(),
                "{reason:?}: the windows are the user's"
            );
            assert!(
                d.begin_takeover(7).is_empty(),
                "{reason:?}: no Takeover without a session"
            );
            assert!(!d.get(7).unwrap().takeover);
        }
    }

    #[test]
    fn closed_connection_ends_and_retires() {
        let mut d = displays();
        assert_eq!(d.connection_closed(1), vec![7]);
        assert!(d.for_session("s").is_none());
        assert!(
            d.begin_takeover(7).is_empty(),
            "an ended display has no session to refuse"
        );
        assert!(matches!(
            d.wait_for_control(7),
            Wait::Now(w) if w.resolution == crate::request::Resolution::Ended
        ));
        d.remove(7);
        let ending = d.endings.get(7).expect("kept after removal");
        assert_eq!(ending.reason, EndReason::Disconnected);
        assert_eq!(ending.session_key.as_deref(), Some("s"));
        assert_eq!(d.ended_reason(7), Some(EndReason::Disconnected));
    }

    #[test]
    fn handover_survives_a_later_claim() {
        let mut d = displays();
        let target = WindowTarget {
            pid: 1,
            window_id: 9,
        };
        let display = d.get_mut(7).unwrap();
        display.claim(target, Origin::HandedOver, None);
        display.claim(target, Origin::Placed, None);
        assert_eq!(display.records[&9].origin, Origin::HandedOver);
        display.set_disposition(target, Disposition::Close);
        assert_eq!(
            default_fate(Some(Origin::HandedOver), Some(Disposition::Close), false),
            Fate::GiveBack
        );
    }

    #[test]
    fn a_simulated_user_display_uses_the_users_placement_rules() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        let window = WindowTarget {
            pid: 5,
            window_id: 1,
        };
        let user = DisplayRole::from_hardware(0x610, 1, false);
        let agent = DisplayRole::from_hardware(0x5353, 1, false);
        let stage = DisplayRole::from_hardware(0x5353, 1, true);
        for source in [user, stage] {
            assert!(source.accepts_window_request());
            assert!(
                !display.is_stray_from(window, false, source, true),
                "not our app"
            );
        }
        display.started.insert(window.pid);
        for source in [user, stage] {
            assert!(display.is_stray_from(window, false, source, true));
            assert!(
                !display.is_stray_from(window, true, source, true),
                "recorded elsewhere"
            );
        }
        assert!(
            display.is_stray_from(window, false, agent, false),
            "AeroSpace still files the window in the user's workspace, so geometry alone is not a placement"
        );
        assert!(!agent.accepts_window_request());
        assert!(!display.is_stray_from(window, false, agent, true));
        display.give_back(window);
        for source in [user, stage] {
            assert!(
                !display.is_stray_from(window, false, source, true),
                "taken back"
            );
        }
        let closet = DisplayRole::from_hardware(0x4145, 1, true);
        assert!(!closet.accepts_window_request());
        assert!(!display.is_stray_from(window, false, closet, true));
    }

    #[test]
    fn a_window_taken_back_is_never_a_stray() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        let ours = WindowTarget {
            pid: 5,
            window_id: 1,
        };
        let users = WindowTarget {
            pid: 6,
            window_id: 2,
        };
        display.started.insert(5);
        assert!(display.is_stray(ours, false));
        assert!(
            !display.is_stray(ours, true),
            "on another display's records"
        );
        assert!(
            !display.is_stray(users, false),
            "an app the agent didn't start"
        );
        display.claim(ours, Origin::Launched, None);
        display.give_back(ours);
        assert!(!display.is_stray(ours, false));
        assert!(display.released.contains(&5));
        // The app is the user's now: its next window isn't a stray either.
        let next = WindowTarget {
            pid: 5,
            window_id: 3,
        };
        assert!(!display.is_stray(next, false));
        // Handed over again, it's the agent's.
        display.claim(ours, Origin::HandedOver, None);
        assert!(!display.returned.contains(&1));
    }

    #[test]
    fn a_recorded_window_that_left_the_display_is_a_stray() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        // Handed over: an app the agent didn't start.
        let given = WindowTarget {
            pid: 6,
            window_id: 2,
        };
        display.claim(given, Origin::HandedOver, None);
        assert!(display.is_stray(given, false));
        assert!(!display.is_stray(given, true));
        display.give_back(given);
        assert!(!display.is_stray(given, false), "taken back");
    }

    #[test]
    fn a_display_the_user_closed_stays_closed_by_them() {
        let mut d = displays();
        assert!(d.end(7, EndReason::ClosedByUser));
        assert!(
            !d.end(7, EndReason::Disconnected),
            "the first reason stands"
        );
        assert!(d.remove(7).is_some());
        assert_eq!(d.ended_reason(7), Some(EndReason::ClosedByUser));
    }

    #[test]
    fn a_window_the_user_made_is_never_a_stray() {
        let mut d = displays();
        let display = d.get_mut(7).unwrap();
        display.started.insert(5);
        let made = WindowTarget {
            pid: 5,
            window_id: 4,
        };
        display.user_made.insert(4);
        assert!(!display.is_stray(made, false));
    }

    #[test]
    fn fates() {
        assert_eq!(
            default_fate(Some(Origin::Launched), None, false),
            Fate::Close
        );
        assert_eq!(
            default_fate(Some(Origin::Placed), None, false),
            Fate::GiveBack
        );
        assert_eq!(default_fate(None, None, true), Fate::Close);
        assert_eq!(default_fate(None, None, false), Fate::GiveBack);
        assert_eq!(
            default_fate(Some(Origin::Found), Some(Disposition::Keep), false),
            Fate::GiveBack
        );
    }

    #[test]
    fn a_frame_request_in_screenshot_pixels_lands_on_the_display() {
        use super::{FrameRequest, frame_in_shot};
        let area = Rect::new(4448.0, -870.0, 2560.0, 1600.0);
        let scale = super::shot_scale((2560.0, 1600.0));
        let current = Rect::new(4548.0, -770.0, 800.0, 600.0);
        // x, y, width and height scale up to points from the display corner.
        let all = FrameRequest {
            x: Some(40.0),
            y: Some(30.0),
            width: Some(600.0),
            height: Some(400.0),
        };
        let frame = all.resolve(current, area, scale);
        assert_eq!(frame.x, 4448.0 + 40.0 / scale);
        assert_eq!(frame.width, 600.0 / scale);
        let back = frame_in_shot(frame, area, scale);
        assert_eq!(back, Rect::new(40.0, 30.0, 600.0, 400.0));
        // A size alone keeps the window where it is.
        let size = FrameRequest {
            width: Some(250.0),
            ..Default::default()
        };
        assert_eq!(
            size.resolve(current, area, 0.5),
            Rect::new(4548.0, -770.0, 500.0, 600.0)
        );
        assert!(FrameRequest::default().is_empty());
        assert!(!size.is_empty());
    }

    #[test]
    fn an_explicit_frame_stays_below_the_same_reserved_strip_that_rejects_input() {
        use super::{FrameRequest, frame_in_shot, shot_scale};
        let area = Rect::new(4448.0, -1931.0, 1440.0, 900.0);
        let scale = shot_scale((1440.0, 900.0));
        let asked = FrameRequest {
            x: Some(0.0),
            y: Some(0.0),
            width: Some(1356.0),
            height: Some(848.0),
        };
        let resolved = asked.resolve_with_top_inset(area, area, scale, 33.0);
        assert_eq!(
            resolved.y, -1898.0,
            "a requested full-display frame must not keep its toolbar in the reserved strip"
        );
        assert_eq!(resolved.max_y(), area.max_y());
        assert!(resolved.width <= area.width);
        let response = frame_in_shot(resolved, area, scale);
        assert!(response.y >= 31.0);
        assert!(response.height < 848.0);
        let oversized = FrameRequest {
            width: Some(3000.0),
            height: Some(2000.0),
            ..Default::default()
        };
        assert_eq!(
            oversized.resolve_with_top_inset(area, area, scale, 33.0),
            Rect::new(4448.0, -1898.0, 1440.0, 867.0)
        );
        let ordinary = Rect::new(4500.0, -1800.0, 800.0, 600.0);
        let partial = FrameRequest {
            y: Some(60.0),
            ..Default::default()
        };
        let moved = partial.resolve_with_top_inset(ordinary, area, scale, 33.0);
        assert_eq!(
            moved.y,
            area.y + 60.0 / scale,
            "the inset is a constraint, not an extra coordinate offset"
        );
        assert_eq!(moved.height, ordinary.height);
        assert_eq!(moved.x, ordinary.x);
    }

    #[test]
    fn a_frame_request_never_reaches_past_the_display() {
        use super::FrameRequest;
        let area = Rect::new(5000.0, 0.0, 1280.0, 800.0);
        let current = Rect::new(5100.0, 100.0, 400.0, 300.0);
        // Growing at the right edge shifts the window back in.
        let wide = FrameRequest {
            width: Some(1000.0),
            ..Default::default()
        };
        assert_eq!(
            wide.resolve(Rect::new(5900.0, 100.0, 380.0, 300.0), area, 1.0),
            Rect::new(5280.0, 100.0, 1000.0, 300.0)
        );
        // Larger than the display: as large as the display.
        let huge = FrameRequest {
            x: Some(-50.0),
            width: Some(1320.0),
            height: Some(900.0),
            ..Default::default()
        };
        assert_eq!(
            huge.resolve(current, area, 1.0),
            Rect::new(5000.0, 0.0, 1280.0, 800.0)
        );
    }

    // MARK: One session, several displays (ADR 0016)

    fn session_owner(key: &str, connection: u64, title: &str) -> Option<Owner> {
        Some(Owner {
            session_key: key.into(),
            client: "Codex".into(),
            title: title.into(),
            connection,
        })
    }

    /// Session "s" uses displays 7 and 8; session "t" uses 9.
    fn two_of_one_session() -> Displays<()> {
        let mut d = displays();
        d.add(
            8,
            "Agent Screen 2".into(),
            DEFAULT_SIZE,
            session_owner("s", 1, "退票"),
            (),
        );
        d.add(
            9,
            "Agent Screen 3".into(),
            DEFAULT_SIZE,
            session_owner("t", 2, "Other"),
            (),
        );
        d
    }

    fn launched(window: WindowId) -> WindowTarget {
        WindowTarget {
            pid: 5,
            window_id: window,
        }
    }

    #[test]
    fn a_session_with_two_displays_reuses_the_latest() {
        let d = two_of_one_session();
        assert_eq!(d.of_session("s"), vec![7, 8]);
        assert_eq!(d.for_session("s").map(|d| d.id), Some(8));
        assert_eq!(d.of_session("t"), vec![9]);
        assert!(d.same_session(7, 8) && !d.same_session(8, 9));
        assert_ne!(d.get(7).unwrap().label(), d.get(8).unwrap().label());
    }

    #[test]
    fn the_session_authorization_covers_both_displays() {
        let mut d = two_of_one_session();
        grant_safari(&mut d);
        assert_eq!(over(&mut d, 8, users(1), &safari()), Ok(()));
        assert_eq!(
            over(&mut d, 9, users(2), &safari()),
            Err(Refusal::NotGranted),
            "another session's grant is its own"
        );
        // A revoke from either display revokes it for the session.
        d.access_mut(8).unwrap().revoke(None).unwrap();
        assert_eq!(
            over(&mut d, 7, users(3), &safari()),
            Err(Refusal::NotGranted)
        );
        // A window taken back on one display stays out of the grant on the
        // other.
        d.access_mut(7).unwrap().grant_all();
        d.give_back(8, users(1)).unwrap();
        assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Excluded));
    }

    #[test]
    fn a_takeover_pauses_the_grant_on_its_own_display_only() {
        let mut d = two_of_one_session();
        grant_safari(&mut d);
        d.begin_takeover(7);
        assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Takeover));
        assert_eq!(over(&mut d, 8, users(1), &safari()), Ok(()));
    }

    /// A display the user made with Peek's +: no owner. A window on it is
    /// the user's, as on their screen (ADR 0017, amended 2026-12-11). In
    /// the incident WeChat sat on one, and every place_window answered
    /// "isn't yours. Ask the user", in YOLO too.
    #[test]
    fn a_display_no_session_holds_gives_its_windows_like_the_users_screen() {
        use crate::placement::Holder;
        let mut d = displays();
        d.add(20, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
        d.add(21, "Agent Screen 3".into(), DEFAULT_SIZE, None, ());
        d.transit.display = Some(21);
        assert_eq!(d.get(20).unwrap().holder(Some("s")), Holder::Unheld);
        assert!(d.get(20).unwrap().is_unheld());
        assert_eq!(
            d.unheld_ids(),
            vec![20],
            "the Transit Display has its own rules"
        );
        // A record it has keeps the window from no agent.
        let wechat = users(3);
        d.get_mut(20)
            .unwrap()
            .claim(wechat, Origin::HandedOver, None);
        assert!(!d.owned_elsewhere(7, wechat));
        assert_eq!(d.held_by(7, wechat, Some(20)), None);
        // YOLO takes it as the mode's Handover, and the display it left
        // forgets it, so dismissing that display doesn't pull it back.
        assert_eq!(
            over(
                &mut d,
                7,
                wechat,
                &Authority::Mode(crate::autonomy::Mode::Yolo)
            ),
            Ok(())
        );
        assert!(!d.get(20).unwrap().records.contains_key(&3));
        assert_eq!(d.get(7).unwrap().records[&3].origin, Origin::HandedOver);
        // An agent's display is never unheld, live or ended.
        assert!(!d.get(7).unwrap().is_unheld());
        d.end(7, EndReason::Finished);
        assert_eq!(d.get(7).unwrap().holder(Some("s")), Holder::Review);
        assert!(!d.unheld_ids().contains(&7));
    }

    #[test]
    fn the_session_own_other_display_is_mine() {
        use crate::placement::Holder;
        let mut d = two_of_one_session();
        assert_eq!(d.get(8).unwrap().holder(Some("s")), Holder::Mine);
        assert_eq!(d.get(9).unwrap().holder(Some("s")), Holder::OtherSession);
        assert_eq!(d.get(8).unwrap().holder(Some("t")), Holder::OtherSession);
        assert_eq!(d.get(8).unwrap().holder(None), Holder::OtherSession);
        d.end(8, EndReason::Finished);
        assert_eq!(d.get(8).unwrap().holder(Some("s")), Holder::Review);
    }

    #[test]
    fn a_window_on_the_session_other_display_is_not_held_elsewhere() {
        let mut d = two_of_one_session();
        let display = d.get_mut(7).unwrap();
        display.started.insert(5);
        display.claim(launched(1), Origin::Launched, None);
        assert!(!d.owned_elsewhere(8, launched(1)), "the same session");
        assert!(d.owned_elsewhere(9, launched(1)), "another session");
        // A window of an app display 7 started, off every display, is a
        // stray of display 8 too, and never of the other session's 9.
        let window = launched(2);
        assert!(d.is_session_stray(8, window, false, DisplayRole::User, false));
        assert!(!d.is_session_stray(9, window, false, DisplayRole::User, false));
    }

    #[test]
    fn a_window_taken_back_on_one_display_is_no_stray_of_the_session() {
        let mut d = two_of_one_session();
        // Display 7 still records a window display 8 placed, as after a
        // move that failed and put the record back (#413).
        d.get_mut(7)
            .unwrap()
            .claim(launched(1), Origin::Launched, None);
        d.get_mut(8)
            .unwrap()
            .claim(launched(1), Origin::Launched, None);
        let record = d.get(8).unwrap().records.get(&1).cloned();
        assert!(d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
        d.give_back(8, launched(1)).unwrap();
        assert!(!d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
        assert!(
            !d.is_session_stray(7, launched(1), false, DisplayRole::User, false),
            "nor of the session's other display"
        );
        // A failed move putting its record back doesn't make it the
        // agent's again on either display.
        d.restore_record_on(8, 1, record.clone());
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        d.restore_record_on(7, 1, record);
        assert!(!d.get(7).unwrap().records.contains_key(&1));

        // Explicit user Hand Over clears the session's stale take-back mark.
        let ticket = d.hand_over(7, launched(1), &Authority::User, None).unwrap();
        assert!(d.commit_hand_over(7, &ticket, None));
        assert!(!d.get(8).unwrap().returned.contains(&1));
        assert!(d.is_session_stray(7, launched(1), false, DisplayRole::User, false));
    }

    #[test]
    fn undo_move_does_not_restore_either_display_after_take_back() {
        let mut d = two_of_one_session();
        d.get_mut(7)
            .unwrap()
            .claim(launched(1), Origin::Launched, None);
        let moved = d.move_between(7, 8, launched(1), false).unwrap();
        // User takes the window back on the destination display before rollback.
        d.give_back(8, launched(1)).unwrap();
        d.undo_move(moved);
        assert!(!d.get(7).unwrap().records.contains_key(&1));
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        assert!(!d.is_session_stray(7, launched(1), false, DisplayRole::User, false));
        assert!(!d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
    }

    #[test]
    fn review_display_take_back_and_third_sibling_return_cover_whole_session() {
        let mut d = two_of_one_session();
        d.add(
            10,
            "Agent Screen 4".into(),
            DEFAULT_SIZE,
            session_owner("s", 1, "Review"),
            (),
        );
        // Take Back recorded on a Review Display blocks live siblings from
        // treating the window as a stray, restoring records, or moving it.
        d.get_mut(10)
            .unwrap()
            .claim(launched(1), Origin::Launched, None);
        d.end(10, EndReason::Finished);
        d.get_mut(7)
            .unwrap()
            .claim(launched(1), Origin::Launched, None);
        let rec = d.get(7).unwrap().records.get(&1).cloned();
        let moved = d.move_between(7, 8, launched(1), false).unwrap();
        d.give_back(10, launched(1)).unwrap();

        assert!(!d.is_session_stray(7, launched(1), false, DisplayRole::User, false));
        assert!(!d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
        d.undo_move(moved);
        assert!(!d.get(7).unwrap().records.contains_key(&1));
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        d.restore_record_on(7, 1, rec);
        assert!(!d.get(7).unwrap().records.contains_key(&1));

        // A third live display's Take Back blocks move_between on the other two.
        d.add(
            11,
            "Agent Screen 5".into(),
            DEFAULT_SIZE,
            session_owner("s", 1, "Third"),
            (),
        );
        d.get_mut(7)
            .unwrap()
            .claim(launched(2), Origin::Launched, None);
        d.give_back(11, launched(2)).unwrap();
        assert!(d.move_between(7, 8, launched(2), true).is_err());
        assert_eq!(d.first_movable(8, &[(7, launched(2))]), None);

        // Stale rollback does not clobber a newer Hand Over.
        let serial = d.claim_on(7, launched(3), Origin::Placed, None);
        let ticket = d.hand_over(7, launched(3), &Authority::User, None).unwrap();
        assert!(d.commit_hand_over(7, &ticket, None));
        d.restore_record_on_if(7, 3, serial, None);
        assert_eq!(
            d.get(7).unwrap().records.get(&3).map(|r| r.origin),
            Some(Origin::HandedOver)
        );

        // Stale `undo_move` does not clobber a newer replacement record on `to`
        // even when a sibling display has a `returned` mark for that window.
        d.get_mut(7)
            .unwrap()
            .claim(launched(4), Origin::Launched, None);
        let stale_move = d.move_between(7, 8, launched(4), false).unwrap();
        d.claim_on(8, launched(4), Origin::HandedOver, None);
        d.get_mut(10).unwrap().returned.insert(4);
        d.undo_move(stale_move);
        assert_eq!(
            d.get(8).unwrap().records.get(&4).map(|r| r.origin),
            Some(Origin::HandedOver)
        );
        assert!(!d.get(7).unwrap().records.contains_key(&4));
    }

    #[test]
    fn a_window_moves_between_the_session_displays_with_its_record() {
        let mut d = two_of_one_session();
        let home = Home {
            frame: Rect::new(1.0, 2.0, 300.0, 200.0),
            workspace: None,
            minimized: false,
            space: None,
        };
        assert!(
            d.hand_over(7, users(1), &Authority::Once, Some(home.clone()))
                .is_ok()
        );
        let ticket = d.hand_over(7, users(4), &Authority::User, None).unwrap();
        assert!(d.commit_hand_over(7, &ticket, None));
        let display = d.get_mut(7).unwrap();
        display.handing_over.clear();
        display.started.insert(5);
        // A Handover stays a Handover, with its home.
        let moved = d.move_between(7, 8, users(1), true).unwrap();
        assert!(!d.get(7).unwrap().records.contains_key(&1));
        let record = &d.get(8).unwrap().records[&1];
        assert_eq!(
            (record.origin, record.home.clone()),
            (Origin::HandedOver, Some(home.clone()))
        );
        assert_eq!(d.handovers_at_end(8), Vec::new(), "not ended yet");
        // The move failed: both records are as they were.
        d.undo_move(moved);
        assert_eq!(d.get(7).unwrap().records[&1].home, Some(home));
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        // A window display 7 never recorded, of an app it started.
        d.move_between(7, 8, launched(2), true).unwrap();
        assert_eq!(d.get(8).unwrap().records[&2].origin, Origin::Launched);
        // Never onto another session's display, and never from a display
        // the user is operating.
        assert!(d.move_between(8, 9, launched(2), true).is_err());
        d.begin_takeover(8);
        let refused = d.move_between(8, 7, launched(2), true).unwrap_err();
        assert!(refused.contains("operating display 8"), "{refused}");
    }

    /// The mark a regather leaves on a window that left on its own lasts
    /// while the window is away: a placement that fails puts the record
    /// back with it, and one that claims the window again drops it.
    #[test]
    fn a_window_that_left_on_its_own_stays_marked_until_placed_again() {
        let mut d = two_of_one_session();
        d.get_mut(7).unwrap().started.insert(5);
        d.claim_on(7, launched(1), Origin::Launched, None);
        d.claim_on(7, users(2), Origin::HandedOver, None);
        let left = |d: &Displays<()>, id, window| d.get(id).unwrap().records[&window].left;
        assert!(!left(&d, 7, 1) && !left(&d, 7, 2));
        d.mark_left_on(7, 1, true);
        d.mark_left_on(7, 2, true);
        d.mark_left_on(7, 3, true);
        assert!(left(&d, 7, 1) && left(&d, 7, 2));
        assert!(!d.get(7).unwrap().records.contains_key(&3), "no record");
        // Still a stray the agent can place.
        assert!(d.get(7).unwrap().is_stray(launched(1), false));

        // place_window claims it, the app refuses, the record comes back.
        let before = d.get(7).unwrap().records.get(&1).cloned();
        d.claim_on(7, launched(1), Origin::Placed, None);
        assert!(!left(&d, 7, 1), "placed again");
        d.restore_record_on(7, 1, before);
        assert!(left(&d, 7, 1), "it didn't stay: away as before");

        // A Handover placed again keeps its record and loses the mark.
        d.claim_on(7, users(2), Origin::Placed, None);
        let record = &d.get(7).unwrap().records[&2];
        assert!(record.origin == Origin::HandedOver && !record.left);

        // Moved to the session's other display: placed there.
        d.move_between(7, 8, launched(1), true).unwrap();
        assert!(!left(&d, 8, 1));
        // Home again, as a regather saw.
        d.mark_left_on(8, 1, true);
        d.mark_left_on(8, 1, false);
        assert!(!left(&d, 8, 1));
    }

    /// place_window reads the record, claims the window and holds it for
    /// over a second. A regather that marks the record meanwhile saw the
    /// window leave on its own: a placement that then fails puts the old
    /// record back and keeps that mark.
    #[test]
    fn a_mark_made_while_a_placement_ran_outlasts_its_failure() {
        let mut d = two_of_one_session();
        d.get_mut(7).unwrap().started.insert(5);
        d.claim_on(7, launched(1), Origin::Launched, None);
        let before = d.get(7).unwrap().records.get(&1).cloned();
        assert!(before.as_ref().is_some_and(|r| !r.left));
        d.claim_on(7, launched(1), Origin::Placed, None);
        d.mark_left_on(7, 1, true);
        d.restore_record_on(7, 1, before);
        let record = &d.get(7).unwrap().records[&1];
        assert!(record.left, "the regather's mark stays");
        assert!(record.origin == Origin::Launched, "the record from before");

        // A window with no record before has none after, mark or not.
        d.claim_on(7, launched(3), Origin::Placed, None);
        d.mark_left_on(7, 3, true);
        d.restore_record_on(7, 3, None);
        assert!(!d.get(7).unwrap().records.contains_key(&3));
    }

    #[test]
    fn taking_a_window_back_releases_its_app_on_every_session_display() {
        let mut d = two_of_one_session();
        d.get_mut(7).unwrap().started.insert(5);
        d.move_between(7, 8, launched(1), true).unwrap();
        d.give_back(8, launched(1)).unwrap();
        let first = d.get(7).unwrap();
        assert!(!first.started.contains(&5) && first.released.contains(&5));
        assert!(!d.is_session_stray(7, launched(2), false, DisplayRole::User, false));
    }

    /// Off-thread window queries read `recorded_owners`; main-thread code
    /// reads `recorded_display_of`. A display made from Peek has no session,
    /// so it is neither live nor ended, and the snapshot skipped its records
    /// (#289).
    #[test]
    fn the_owner_snapshot_agrees_with_the_owner_lookup() {
        let mut d = two_of_one_session();
        d.add(10, "Agent Screen 4".into(), DEFAULT_SIZE, None, ());
        // 41 only on the Peek display; 42 on a Review Display and a live one;
        // 43 on the Peek display and a live one; 44 only on a Review Display.
        d.get_mut(10)
            .unwrap()
            .claim(launched(41), Origin::Placed, None);
        d.get_mut(9)
            .unwrap()
            .claim(launched(42), Origin::Placed, None);
        d.get_mut(9)
            .unwrap()
            .claim(launched(44), Origin::Placed, None);
        assert!(d.end(9, EndReason::Finished));
        d.get_mut(8)
            .unwrap()
            .claim(launched(42), Origin::Placed, None);
        d.get_mut(10)
            .unwrap()
            .claim(launched(43), Origin::Placed, None);
        d.get_mut(7)
            .unwrap()
            .claim(launched(43), Origin::Placed, None);
        let owners = d.recorded_owners();
        for window in [41, 42, 43, 44] {
            assert_eq!(
                owners.get(&window).copied(),
                d.recorded_display_of(window),
                "window {window}"
            );
        }
        assert_eq!(owners.get(&41), Some(&10));
        assert_eq!(owners.get(&42), Some(&8));
        assert_eq!(owners.get(&43), Some(&7));
    }

    #[test]
    fn space_eligible_resolves_canonical_owner_and_tracks_takeover_and_left() {
        let mut d = two_of_one_session();
        let sink = std::sync::Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        d.bind_space_eligible(sink.clone());
        // Ownerless Peek display (id 10): never eligible for Space regather.
        d.add(10, "Agent Screen 4".into(), DEFAULT_SIZE, None, ());
        d.claim_on(10, launched(41), Origin::Placed, None);
        // Duplicate record on both Peek (10) and live display (7): canonical owner is 7.
        d.claim_on(10, launched(42), Origin::Placed, None);
        d.claim_on(7, launched(42), Origin::Placed, None);
        // Duplicate record on two live displays (7 and 8): canonical owner is first live (7).
        d.claim_on(7, launched(43), Origin::Placed, None);
        d.claim_on(8, launched(43), Origin::Placed, None);
        // Review/ended display (9): excluded.
        d.claim_on(9, launched(44), Origin::Placed, None);
        assert!(d.end(9, EndReason::Finished));

        let snap = || sink.read().unwrap().clone();
        assert_eq!(snap().get(&41), None);
        assert_eq!(snap().get(&42), Some(&(7, launched(42).pid)));
        assert_eq!(snap().get(&43), Some(&(7, launched(43).pid)));
        assert_eq!(snap().get(&44), None);

        // Marking `left` removes window from the eligible sink immediately.
        d.mark_left_on(7, 42, true);
        assert_eq!(snap().get(&42), None);
        assert_eq!(snap().get(&43), Some(&(7, launched(43).pid)));
        d.mark_left_on(7, 42, false);
        assert_eq!(snap().get(&42), Some(&(7, launched(42).pid)));

        // Takeover on display 7 excludes its windows immediately, and hand-back restores them.
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(snap().get(&42), None);
        assert_eq!(snap().get(&43), None);
        assert!(!d.end_takeover(7).is_empty());
        assert_eq!(snap().get(&42), Some(&(7, launched(42).pid)));
        assert_eq!(snap().get(&43), Some(&(7, launched(43).pid)));
    }

    /// A failed Handover puts the window's record back as it was; the
    /// snapshot other threads read follows each step (ADR 0018).
    #[test]
    fn a_restored_record_reaches_the_owner_snapshot() {
        let mut d = two_of_one_session();
        let sink = std::sync::Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        d.bind_recorded_owners(sink.clone());
        d.get_mut(7)
            .unwrap()
            .claim(launched(50), Origin::Placed, None);
        d.publish_recorded_owners();
        let record = d.get(7).unwrap().records.get(&50).cloned();
        assert_eq!(sink.read().unwrap().get(&50), Some(&7));
        d.forget_on(7, 50);
        assert_eq!(sink.read().unwrap().get(&50), None);
        d.restore_record_on(7, 50, record);
        assert_eq!(sink.read().unwrap().get(&50), Some(&7));
        d.restore_record_on(7, 50, None);
        assert_eq!(sink.read().unwrap().get(&50), None);
    }

    #[test]
    fn the_ledger_keeps_live_displays_with_the_apps_still_theirs() {
        let mut d = two_of_one_session();
        d.get_mut(7).unwrap().started.extend([5, 6]);
        d.get_mut(9).unwrap().started.insert(70);
        // A display made from Peek has no session.
        d.add(10, "Agent Screen 4".into(), DEFAULT_SIZE, None, ());
        assert_eq!(
            d.live_apps(),
            vec![
                (7, "s".into(), vec![5, 6]),
                (8, "s".into(), vec![]),
                (9, "t".into(), vec![70]),
            ]
        );
        // The user takes app 5's window back, and closes session t's display.
        d.give_back(7, launched(1)).unwrap();
        assert!(d.end(9, EndReason::ClosedByUser));
        assert_eq!(
            d.live_apps(),
            vec![(7, "s".into(), vec![6]), (8, "s".into(), vec![])]
        );
        // end_display hands display 7's apps to the session's other one.
        assert!(d.end(7, EndReason::Finished));
        assert_eq!(d.live_apps(), vec![(8, "s".into(), vec![6])]);
    }

    #[test]
    fn ending_one_display_keeps_the_grant_for_the_other() {
        let mut d = two_of_one_session();
        d.access_mut(7).unwrap().grant_all();
        assert!(d.end(7, EndReason::Finished));
        assert_eq!(d.of_session("s"), vec![8]);
        assert_eq!(d.for_session("s").map(|d| d.id), Some(8));
        assert!(d.access(8).unwrap().scope.is_some());
        assert_eq!(over(&mut d, 8, users(1), &safari()), Ok(()));
        assert!(d.end(8, EndReason::Finished));
        assert_eq!(d.sessions.get("s").unwrap().access.scope, None);
        assert!(d.for_session("s").is_none());
    }

    #[test]
    fn a_closed_connection_ends_every_session_display_and_the_grant_once() {
        let mut d = two_of_one_session();
        d.access_mut(7).unwrap().grant_all();
        let revokes = d.access(7).unwrap().revokes;
        assert_eq!(d.connection_closed(1), vec![7, 8]);
        assert!(d.get(7).unwrap().is_ended() && d.get(8).unwrap().is_ended());
        let access = &d.sessions.get("s").unwrap().access;
        assert_eq!(access.scope, None);
        assert_eq!(access.revokes, revokes + 1, "cleared once");
        assert!(d.of_session("s").is_empty());
        assert!(d.get(9).unwrap().is_live(), "another session's display");
    }

    #[test]
    fn a_take_back_on_a_review_display_reaches_the_session() {
        let mut d = two_of_one_session();
        d.access_mut(7).unwrap().grant_all();
        assert_eq!(over(&mut d, 7, users(1), &Authority::Once), Ok(()));
        d.get_mut(7)
            .unwrap()
            .claim(launched(2), Origin::Launched, None);
        d.get_mut(8).unwrap().started.insert(5);
        assert!(d.end(7, EndReason::Finished));
        // The user takes both back from the Review Display.
        d.give_back(7, users(1)).unwrap();
        d.give_back(7, launched(2)).unwrap();
        assert_eq!(over(&mut d, 8, users(1), &safari()), Err(Refusal::Excluded));
        let live = d.get(8).unwrap();
        assert!(!live.started.contains(&5) && live.released.contains(&5));
        // Once the session has no live display, nothing carries over.
        assert!(d.end(8, EndReason::Finished));
        d.give_back(8, users(3)).unwrap();
        assert!(d.sessions.get("s").unwrap().access.excluded.is_empty());
    }

    #[test]
    fn ending_the_launch_display_hands_its_apps_to_the_session() {
        let mut d = two_of_one_session();
        let first = d.get_mut(7).unwrap();
        first.started.insert(5);
        first.user_made.insert(3);
        first.claim(launched(4), Origin::Launched, None);
        d.move_between(7, 8, launched(1), true).unwrap();
        assert!(d.end(7, EndReason::Finished));
        assert_eq!(d.starter_of(5), Some(8));
        // The app's next window is display 8's stray, and no display holds
        // it against the session.
        assert!(!d.owned_elsewhere(8, launched(2)));
        assert!(d.is_session_stray(8, launched(2), false, DisplayRole::User, false));
        assert!(!d.is_session_stray(8, launched(3), false, DisplayRole::User, false));
        assert!(d.owned_elsewhere(9, launched(2)), "another session");
        // The window left on display 7 stays there for review.
        assert!(d.get(7).unwrap().records.contains_key(&4));
        // A session with no live display left keeps its apps where they were.
        assert!(d.end(8, EndReason::Finished));
        assert!(d.get(8).unwrap().started.contains(&5));
        assert_eq!(d.starter_of(5), None);
    }

    #[test]
    fn a_window_the_user_took_back_or_made_does_not_move_between_displays() {
        let mut d = two_of_one_session();
        let first = d.get_mut(7).unwrap();
        first.started.insert(5);
        first.claim(launched(1), Origin::Launched, None);
        first.user_made.insert(2);
        // Take Back gives the window back before it moves home.
        d.give_back(7, launched(1)).unwrap();
        for window in [1, 2] {
            let refused = d.move_between(7, 8, launched(window), true).unwrap_err();
            assert!(refused.contains("the user's"), "{refused}");
        }
        assert!(!d.get(8).unwrap().records.contains_key(&1));
    }

    #[test]
    fn a_takeover_holds_only_a_window_on_its_display() {
        let mut d = two_of_one_session();
        d.get_mut(7).unwrap().started.insert(5);
        d.begin_takeover(7);
        assert!(d.move_between(7, 8, launched(1), true).is_err());
        // A stray display 7 recorded sits on the user's screen.
        assert!(d.move_between(7, 8, launched(1), false).is_ok());
    }

    #[test]
    fn the_grant_lasts_until_the_session_last_connection_closes() {
        let mut d = two_of_one_session();
        // The session's MCP server restarted: a second connection.
        d.add(
            10,
            "Agent Screen 4".into(),
            DEFAULT_SIZE,
            session_owner("s", 3, "订机票"),
            (),
        );
        d.access_mut(7).unwrap().grant_all();
        assert_eq!(d.connection_closed(1), Vec::<DisplayId>::new());
        assert!(d.get(7).unwrap().is_live());
        assert!(d.get(8).unwrap().is_live());
        assert!(d.access(10).unwrap().scope.is_some());
        assert_eq!(d.connection_closed(3), vec![7, 8, 10]);
        assert_eq!(d.sessions.get("s").unwrap().access.scope, None);
    }

    #[test]
    fn displays_of_one_session_get_distinct_titles_as_they_join() {
        let mut d = displays();
        for id in [8, 9] {
            d.add(id, "Agent Screen".into(), DEFAULT_SIZE, owner(1), ());
        }
        let titles: Vec<String> = [7, 8, 9]
            .iter()
            .map(|&id| d.get(id).unwrap().owner.as_ref().unwrap().title.clone())
            .collect();
        assert_eq!(titles, ["订机票", "订机票 2", "订机票 3"]);
        // Another session keeps its own title.
        d.add(
            10,
            "Agent Screen".into(),
            DEFAULT_SIZE,
            session_owner("t", 2, "订机票"),
            (),
        );
        assert_eq!(d.get(10).unwrap().owner.as_ref().unwrap().title, "订机票");
    }

    #[test]
    fn place_window_by_app_skips_the_user_windows_on_other_displays() {
        let mut d = two_of_one_session();
        d.add(
            10,
            "Agent Screen 4".into(),
            DEFAULT_SIZE,
            session_owner("s", 1, "第三"),
            (),
        );
        let first = d.get_mut(7).unwrap();
        first.started.insert(5);
        first.user_made.insert(1);
        first.returned.insert(2);
        let found = [(7, launched(1)), (7, launched(2)), (10, launched(3))];
        assert_eq!(d.first_movable(8, &found), Some((10, launched(3))));
        d.begin_takeover(10);
        assert_eq!(d.first_movable(8, &found), None, "every one refused");
        // Another session's display is never a source.
        assert_eq!(d.first_movable(8, &[(9, launched(4))]), None);
    }

    #[test]
    fn only_end_display_hands_the_apps_on() {
        for reason in [EndReason::ClosedByUser, EndReason::Disconnected] {
            let mut d = two_of_one_session();
            d.get_mut(7).unwrap().started.insert(5);
            assert!(d.end(7, reason));
            assert!(d.get(7).unwrap().started.contains(&5), "{reason:?}");
            assert!(!d.get(8).unwrap().started.contains(&5), "{reason:?}");
            assert_eq!(d.starter_of(5), None);
        }
    }

    #[test]
    fn restart_adoption_records_live_orphan_windows_and_flags_unowned_recalled_windows() {
        let mut d: Displays<()> = Displays::default();
        d.add(
            11,
            "Agent Screen 1".into(),
            DEFAULT_SIZE,
            session_owner("s", 1, "Work"),
            (),
        );
        // Session reconnected after an app restart with pid 500 as an adopted orphan.
        d.get_mut(11).unwrap().started.insert(500);
        let agent_win = WindowTarget {
            pid: 500,
            window_id: 41,
        };
        let recalled_user_win = WindowTarget {
            pid: 600,
            window_id: 42,
        };
        let unowned = d.reconcile_new_display_windows(11, &[agent_win, recalled_user_win]);
        assert_eq!(unowned, vec![recalled_user_win]);
        assert_eq!(d.recorded_display_of(41), Some(11));
        assert_eq!(
            d.get(11).unwrap().records.get(&41).map(|r| r.origin),
            Some(Origin::Launched)
        );
        assert_eq!(d.recorded_display_of(42), None);
    }

    #[test]
    fn user_displays_stay_out_of_virtual_cap_reuse_and_live_apps() {
        let mut d: Displays<()> = Displays::default();
        d.add_user(
            1,
            "Built-in Retina Display".into(),
            (1512.0, 982.0),
            session_owner("s", 1, "Main screen").unwrap(),
            (),
        );
        assert!(d.get(1).unwrap().is_user_display());
        assert!(!d.get(1).unwrap().is_virtual());
        assert!(d.in_use_by(1, Some("s")));
        assert!(d.for_session("s").is_none());
        assert!(d.of_session("s").is_empty());
        assert!(d.live_apps().is_empty());
        assert_eq!(d.user_displays().count(), 1);
        for id in 10..14 {
            assert!(d.sessions.may_add("s").is_ok());
            d.add(
                id,
                format!("Agent Screen {id}"),
                DEFAULT_SIZE,
                session_owner("s", 1, "Work"),
                (),
            );
        }
        assert!(d.sessions.may_add("s").is_err());
        assert_eq!(d.for_session("s").map(|x| x.id), Some(13));
        assert!(d.end(1, EndReason::Finished));
        assert_eq!(d.user_displays().count(), 0);
        assert_eq!(d.of_session("s").len(), 4);
    }

    #[test]
    fn undo_move_does_not_resurrect_source_after_onward_transfer() {
        let mut d: Displays<()> = Displays::default();
        d.add(
            1,
            "Agent Screen 1".into(),
            DEFAULT_SIZE,
            session_owner("s1", 1, "A"),
            (),
        );
        d.add(
            2,
            "Agent Screen 2".into(),
            DEFAULT_SIZE,
            session_owner("s1", 1, "B"),
            (),
        );
        d.add(
            3,
            "Agent Screen 3".into(),
            DEFAULT_SIZE,
            session_owner("s2", 2, "C"),
            (),
        );
        let w = WindowTarget {
            pid: 99,
            window_id: 700,
        };
        d.claim_on(1, w, Origin::Launched, None);
        let moved = d.move_between(1, 2, w, true).expect("A -> B move");
        // Onward transfer from B (session s1) to C (session s2) removes B's
        // record and bumps its serial; a late rollback of A -> B must leave C
        // owning the window and never resurrect A's record (#413).
        let _transferred = d.transfer(2, 3, w).expect("B -> C transfer");
        d.undo_move(moved);
        assert_eq!(d.recorded_display_of(700), Some(3));
        assert!(!d.get(1).unwrap().records.contains_key(&700));
        assert!(!d.get(2).unwrap().records.contains_key(&700));
        assert!(d.get(3).unwrap().records.contains_key(&700));
    }

    #[test]
    fn restore_record_keeps_disposition_and_left() {
        let mut d: Displays<()> = Displays::default();
        for id in [1, 2] {
            d.add(
                id,
                format!("Agent Screen {id}"),
                DEFAULT_SIZE,
                session_owner("s1", 1, "A"),
                (),
            );
        }
        let w = WindowTarget {
            pid: 99,
            window_id: 701,
        };
        d.claim_on(1, w, Origin::HandedOver, None);
        d.get_mut(1).unwrap().set_disposition(w, Disposition::Keep);
        d.mark_left_on(1, 701, true);
        let stale = d.get(1).unwrap().records.get(&701).cloned().unwrap();
        // A reopen takes the stale record over, then fails to place it.
        d.forget_on(1, 701);
        let serial = d.claim_on(2, w, Origin::Launched, None);
        d.forget_on_if(2, 701, serial);
        assert!(d.restore_record(1, stale.clone()));
        let back = d.get(1).unwrap().records.get(&701).cloned().unwrap();
        assert_eq!(back, stale);
        assert_eq!(back.disposition, Some(Disposition::Keep));
        assert!(back.left);
        // A display that records the window again keeps its record.
        assert!(!d.restore_record(1, stale));
    }
}
