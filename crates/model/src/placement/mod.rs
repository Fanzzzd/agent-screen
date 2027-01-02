//! How `place_window` finds the window an agent names, and what it says
//! when it finds none (#133). An agent named `WeCom` by its process name,
//! 企业微信, and by its bundle id, while `place_window` compared only the
//! window list's owner name, "`WeCom`", and every answer was the same
//! `not_found`.

mod candidates;
pub use candidates::{CandidatePlan, CandidateWindow, WindowKind, select_candidates};

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;

/// An app as an agent named it for `place_window`, with the bundle id that
/// name resolved to once, by a running app's name or bundle id, an
/// installed app's name, or an .app path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedApp {
    text: String,
    bundle_id: Option<String>,
}

impl NamedApp {
    pub fn new(text: &str, resolved_bundle_id: Option<String>) -> Self {
        Self {
            text: text.trim().to_lowercase(),
            bundle_id: resolved_bundle_id.map(|b| b.to_lowercase()),
        }
    }

    /// Whether the window list's owner name alone names the app, so the
    /// app's own name and bundle id needn't be looked up.
    pub fn is_owner(&self, owner: &str) -> bool {
        !self.text.is_empty() && owner.trim().to_lowercase() == self.text
    }

    /// Whether a window with this owner name, of an app with this name and
    /// bundle id, is the app's: any of the three is the name the agent
    /// gave, ignoring case and surrounding spaces, or the bundle id is the
    /// one that name resolved to.
    pub fn is_app(&self, owner: &str, name: Option<&str>, bundle_id: Option<&str>) -> bool {
        let same = |n: &str| n.trim().to_lowercase() == self.text;
        self.is_owner(owner)
            || (!self.text.is_empty() && name.is_some_and(same))
            || bundle_id.is_some_and(|b| {
                let b = b.to_lowercase();
                (!self.text.is_empty() && b == self.text) || self.bundle_id.as_ref() == Some(&b)
            })
    }
}

/// Why a window that exists isn't on screen (#221). `place_window` and
/// `launch_app` bring every kind onto the display themselves, with no
/// Window Request, since the user can't see the window where it is
/// (ADR 0007): a minimized or hidden window comes out unseen, one on another
/// Space moves to the display's Space, and a closed one reopens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutAway {
    /// Minimized to the Dock.
    Minimized,
    /// Its app is hidden.
    Hidden,
    /// Its app keeps it out of sight, on no Space: a closed main window
    /// that a click on the Dock icon brings back.
    Closed,
    /// On another macOS Space.
    OtherSpace,
    /// Closed or on another Space: macOS didn't say which.
    Unknown,
}

impl PutAway {
    /// What a window off screen is, from what Accessibility and the window
    /// server say: whether Accessibility lists it with the app's windows,
    /// whether it says the window is minimized and the app hidden, and how
    /// many Spaces no display shows hold it, -1 when unknown. A window its
    /// app closed but keeps can stay on a Space a display shows, so it
    /// counts none and reads as closed. A window Accessibility doesn't
    /// list can't be brought out, whatever else is true of it.
    pub fn of(listed: bool, minimized: bool, app_hidden: bool, spaces: i32) -> Self {
        match (listed, spaces) {
            (true, _) if app_hidden => Self::Hidden,
            (true, _) if minimized => Self::Minimized,
            (_, 0) => Self::Closed,
            (_, n) if n > 0 => Self::OtherSpace,
            _ => Self::Unknown,
        }
    }

    /// Whether the user's Give list offers it as one that comes out of the
    /// Dock unseen: only a minimized window.
    pub fn comes_out(self) -> bool {
        matches!(self, Self::Minimized)
    }

    /// Whether an agent's `place_window` brings this window itself onto the
    /// display (`bring_out::plan`, `windows::recover_if`): minimized,
    /// hidden with its app, or on another Space. A closed window reopens
    /// through its app instead.
    pub fn recoverable(self) -> bool {
        matches!(self, Self::Minimized | Self::Hidden | Self::OtherSpace)
    }

    /// The more telling of two answers for an app's windows: one `place_window`
    /// could bring out, then another Space, then a closed window.
    pub fn rank(self) -> u8 {
        match self {
            Self::Minimized => 0,
            Self::Hidden => 1,
            Self::OtherSpace => 2,
            Self::Closed => 3,
            Self::Unknown => 4,
        }
    }
}

/// What became of a window an agent asked for by id that isn't one of its
/// strays or a window of the user's on screen. Only a window on the user's
/// screen is named: the agent may have guessed the id of a hidden window
/// or of another agent's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowSighting {
    /// No window has that id.
    Gone,
    /// It exists, but not on screen.
    OffScreen(PutAway),
    /// On the user's screen, but a panel, dialog or menu rather than a
    /// document window.
    NotDocument { app: String },
    /// An out-of-process hosted open/save panel that Accessibility cannot
    /// move (#694). `holder` is `Some` when stranded on an Agent Display, or
    /// `None` on the user's screen.
    HostedPanel {
        app: Option<String>,
        holder: Option<Holder>,
    },
    /// On another Agent Display, which `Holder` has.
    OnAgentDisplay(Holder),
}

/// Who has the Agent Display a window `place_window` didn't offer is on. A
/// `not_found` blames another agent session only when one holds the
/// display: an agent was told other sessions held a window that sat on its
/// own ended display, with no other session running (#161).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// The asking Agent Session uses it: one of its own other displays.
    Mine,
    /// Another Agent Session uses it.
    OtherSession,
    /// A Review Display: its Agent Session stopped using it, and it waits
    /// for the user.
    Review,
    /// A live Agent Display of this app that no Agent Session holds, such
    /// as one the user made with Peek's +. Its windows are the user's:
    /// `place_window` takes or asks for them as the Autonomy Mode allows
    /// (ADR 0017, amended 2026-12-11).
    Unheld,
    /// A display this app doesn't hold: a spare, or another Agent Screen
    /// instance's display.
    Other,
}

/// What `place_window` does next for a window on a display that `holder`
/// has, in the words of the replies that name it. Never "ask the user":
/// `place_window` opens the card itself when the user's word is needed.
const NEXT_FOR_USERS: &str = "Call place_window again: Agent Screen moves the window to your display or asks the user for it on a card, as the user's Autonomy Mode allows";
const NEXT_FOR_SESSION: &str = "Call place_window again: another session's document window comes to you by Window Turn (read turns in the reply)";

impl Holder {
    /// The name replies give the holder, as in `launch_app`'s `windowsOn`.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Mine => "mine",
            Self::OtherSession => "otherSession",
            Self::Review => "review",
            Self::Unheld => "unheld",
            Self::Other => "other",
        }
    }

    /// The holder to name for an app's windows on displays with these
    /// holders: the session's own display first, since `place_window` moves
    /// a window from there, then a Review Display or one no session holds,
    /// since `place_window` takes or asks for their windows, and another
    /// session only when every display is one.
    pub fn of_all(holders: impl IntoIterator<Item = Self>) -> Self {
        let holders: Vec<Self> = holders.into_iter().collect();
        if holders.contains(&Self::Mine) {
            Self::Mine
        } else if holders.contains(&Self::Review) {
            Self::Review
        } else if holders.contains(&Self::Unheld) {
            Self::Unheld
        } else if !holders.is_empty() && holders.iter().all(|h| *h == Self::OtherSession) {
            Self::OtherSession
        } else {
            Self::Other
        }
    }
}

/// The `not_found` message for window `id`, naming `holder_label` when a
/// single holding display is known (#189).
pub fn no_window_named(id: i64, sighting: &WindowSighting, holder_label: Option<&str>) -> String {
    match sighting {
        WindowSighting::Gone => format!(
            "no window has id {id}: it closed, or the id is from another list. Call list_windows with strays: true, or place_window with the app's name"
        ),
        WindowSighting::OffScreen(PutAway::Minimized) => format!(
            "window {id} is minimized to the Dock, and Agent Screen couldn't bring it out onto the display"
        ),
        WindowSighting::OffScreen(PutAway::Hidden) => format!(
            "window {id}'s app is hidden, and Agent Screen couldn't bring the window onto the display while it stays hidden"
        ),
        WindowSighting::OffScreen(PutAway::Closed) => format!(
            "window {id} is closed: its app keeps it out of sight, and reopening it didn't show it"
        ),
        WindowSighting::OffScreen(PutAway::OtherSpace) => format!(
            "window {id} is on another macOS Space, and moving it to this display's Space didn't bring it on screen"
        ),
        WindowSighting::OffScreen(PutAway::Unknown) => format!(
            "window {id} isn't on screen: it is closed or on another macOS Space, and Agent Screen couldn't bring it onto the display"
        ),
        WindowSighting::NotDocument { app } => format!(
            "window {id} ({app}) is a panel or dialog; place_window moves document windows. Place the {app} window it belongs to"
        ),
        WindowSighting::HostedPanel { app, holder } => {
            hosted_panel_window_message(id, app.as_deref(), *holder, holder_label)
        }
        WindowSighting::OnAgentDisplay(Holder::Mine) => format!(
            "window {id} is on another of your Agent Displays, and it moved or closed while place_window looked for it. Call list_windows on your displays, then place_window again"
        ),
        WindowSighting::OnAgentDisplay(Holder::OtherSession) => format!(
            "window {id} is on {}, which another agent session holds, and it moved or closed while place_window looked for it, or it is a panel or dialog. {NEXT_FOR_SESSION}",
            holder_label.unwrap_or("another Agent Display")
        ),
        WindowSighting::OnAgentDisplay(Holder::Review) => format!(
            "window {id} is on {}, an Agent Display whose session ended, waiting for the user to review it, and it moved or closed while place_window looked for it, or it is a panel or dialog. {NEXT_FOR_USERS}",
            holder_label.unwrap_or("an Agent Display")
        ),
        WindowSighting::OnAgentDisplay(Holder::Unheld) => format!(
            "window {id} is on {}, an Agent Display no agent session uses, and it moved or closed while place_window looked for it, or it is a panel or dialog. {NEXT_FOR_USERS}",
            holder_label.unwrap_or("an Agent Display")
        ),
        WindowSighting::OnAgentDisplay(Holder::Other) => match holder_label {
            Some(label) => format!(
                "window {id} is on {label}, a display this Agent Screen doesn't manage, so it can't move the window from there. The user can drag it to their screen; then call place_window again"
            ),
            None => format!(
                "window {id} is on a display this Agent Screen doesn't manage, so it can't move the window from there. The user can drag it to their screen; then call place_window again"
            ),
        },
    }
}

/// What `place_window` knows of an app no window it could offer matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppSighting {
    /// Nothing checked has that name or bundle id.
    Unknown,
    /// Installed, not running.
    NotRunning { name: String },
    /// Running, with no window at all.
    NoWindow { name: String },
    /// Running, with windows that exist but aren't on screen: the most
    /// telling reason among them.
    PutAway { name: String, why: PutAway },
    /// Its only windows on screen are panels and dialogs.
    OnlyPanels { name: String },
    /// Its only matching windows on screen are out-of-process hosted open/save
    /// panels that Accessibility cannot move (#694). `holder` is `Some` when
    /// stranded on Agent Display(s), or `None` on the user's screen.
    OnlyHostedPanels {
        name: String,
        holder: Option<Holder>,
    },
    /// Its document window is on this display already.
    OnThisDisplay { window_id: u32 },
    /// Its document windows on screen are on other Agent Displays, which
    /// `Holder` has.
    OnAgentDisplay(Holder),
}

/// The window a `place_window` call only frames: the one it names by
/// `window_id` when that window is on the display already. An app name
/// never picks one, so a call repeated after a window arrived names the
/// window by its id to get its frame (ADR 0030).
pub fn frame_in_place(wanted: Option<i64>, here: impl IntoIterator<Item = u32>) -> Option<u32> {
    let wanted = wanted?;
    here.into_iter().find(|&w| i64::from(w) == wanted)
}

/// The `not_found` message for an app the agent named. It says what was
/// compared, so an agent can tell a name that matched nothing from an app
/// with no window to offer.
pub fn no_app_window(app: &str, sighting: &AppSighting) -> String {
    no_app_window_named(app, sighting, None)
}

/// Deduplicates holding display labels in order and joins them for `not_found`
/// diagnostics, returning both the formatted text and the unique holder count
/// so titles containing `" and "` stay singular (#189).
pub fn join_holder_labels<'a>(
    labels: impl IntoIterator<Item = &'a str>,
) -> Option<(String, usize)> {
    let mut unique: Vec<&'a str> = Vec::new();
    for label in labels {
        let trimmed = label.trim();
        if !trimmed.is_empty() && !unique.contains(&trimmed) {
            unique.push(trimmed);
        }
    }
    let count = unique.len();
    let text = match unique.as_slice() {
        [] => return None,
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    };
    Some((text, count))
}

/// The `not_found` message for an app the agent named, naming `holder_label`
/// and its unique `count` when holding displays are known (#189).
pub fn no_app_window_named(
    app: &str,
    sighting: &AppSighting,
    holder_label: Option<(&str, usize)>,
) -> String {
    let plural = holder_label.is_some_and(|(_, count)| count > 1);
    let holder_label = holder_label.map(|(text, _)| text);
    match sighting {
        AppSighting::Unknown => format!(
            "nothing matched {app:?}, ignoring case: no window's owner name, no running app's name or bundle id, no installed app macOS knows by that name, and none with that bundle id. Check the name, or pass a window_id"
        ),
        AppSighting::NotRunning { name } => format!(
            "{name} isn't running. Start it with launch_app, which opens its window on the display"
        ),
        AppSighting::NoWindow { name }
        | AppSighting::PutAway {
            name,
            why: PutAway::Closed,
        } => format!(
            "{name} is running, but its window is closed, and reopening it didn't show a window"
        ),
        AppSighting::PutAway {
            name,
            why: PutAway::Minimized,
        } => format!(
            "{name}'s window is minimized to the Dock, and Agent Screen couldn't bring it out onto the display"
        ),
        AppSighting::PutAway {
            name,
            why: PutAway::Hidden,
        } => format!(
            "{name} is hidden, and Agent Screen couldn't bring its window onto the display while it stays hidden"
        ),
        AppSighting::PutAway {
            name,
            why: PutAway::OtherSpace,
        } => format!(
            "{name}'s windows are on another macOS Space, and moving one to this display's Space didn't bring it on screen"
        ),
        AppSighting::PutAway {
            name,
            why: PutAway::Unknown,
        } => format!(
            "{name} is running, but none of its windows is on screen: they are closed or on another macOS Space, and neither a reopen nor a move to this display's Space showed one"
        ),
        AppSighting::OnlyPanels { name } => format!(
            "{name}'s only windows on the user's screen are panels or dialogs; place_window moves document windows. Ask the user to open its main window"
        ),
        AppSighting::OnlyHostedPanels { name, holder } => {
            hosted_panel_app_message(name, *holder, holder_label, plural)
        }
        AppSighting::OnThisDisplay { window_id } => format!(
            "its window {window_id} is on your display already; pass that window_id to set its frame"
        ),
        AppSighting::OnAgentDisplay(Holder::Mine) => {
            "its windows on your other Agent Displays are panels or dialogs, windows the user took back or opened, or on a display the user is operating, so none can move. Call list_windows on those displays, and ask the user for a window of theirs"
                .into()
        }
        AppSighting::OnAgentDisplay(Holder::OtherSession) => match holder_label {
            Some(label) if plural => format!(
                "its windows on screen are on {label}, which other agent sessions hold, and they are panels or dialogs, or they moved while place_window looked. {NEXT_FOR_SESSION}"
            ),
            Some(label) => format!(
                "its windows on screen are on {label}, which another agent session holds, and they are panels or dialogs, or they moved while place_window looked. {NEXT_FOR_SESSION}"
            ),
            None => format!(
                "its windows on screen are on other Agent Displays, which other agent sessions hold, and they are panels or dialogs, or they moved while place_window looked. {NEXT_FOR_SESSION}"
            ),
        },
        AppSighting::OnAgentDisplay(Holder::Review) => match holder_label {
            Some(label) if plural => format!(
                "its windows on screen are on {label}, Agent Displays whose sessions ended, waiting for the user to review them, and they are panels or dialogs, or they moved while place_window looked. {NEXT_FOR_USERS}"
            ),
            Some(label) => format!(
                "its window is on {label}, an Agent Display whose session ended, waiting for the user to review it, and it is a panel or dialog, or it moved while place_window looked. {NEXT_FOR_USERS}"
            ),
            None => format!(
                "its window is on an Agent Display whose session ended, waiting for the user to review it, and it is a panel or dialog, or it moved while place_window looked. {NEXT_FOR_USERS}"
            ),
        },
        AppSighting::OnAgentDisplay(Holder::Unheld) => match holder_label {
            Some(label) if plural => format!(
                "its windows on screen are on {label}, Agent Displays no agent session uses, and they are panels or dialogs, or they moved while place_window looked. {NEXT_FOR_USERS}"
            ),
            Some(label) => format!(
                "its window is on {label}, an Agent Display no agent session uses, and it is a panel or dialog, or it moved while place_window looked. {NEXT_FOR_USERS}"
            ),
            None => format!(
                "its window is on an Agent Display no agent session uses, and it is a panel or dialog, or it moved while place_window looked. {NEXT_FOR_USERS}"
            ),
        },
        AppSighting::OnAgentDisplay(Holder::Other) => match holder_label {
            Some(label) if plural => format!(
                "its windows on screen are on {label}, displays this Agent Screen doesn't manage, so it can't move them from there. The user can drag one to their screen; then call place_window again"
            ),
            Some(label) => format!(
                "its windows on screen are on {label}, a display this Agent Screen doesn't manage, so it can't move them from there. The user can drag one to their screen; then call place_window again"
            ),
            None => {
                "its windows on screen are on a display this Agent Screen doesn't manage, so it can't move them from there. The user can drag one to their screen; then call place_window again"
                    .into()
            }
        },
    }
}

/// What a frame write did to a window, judged by the frame it has after the
/// write rather than by the app's Accessibility answer. Chromium answers a
/// size write with an error even when the window takes the size, and
/// `place_window` called a Dia window that had moved and resized rejected
/// (#167).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameWrite {
    /// The window has the frame asked for.
    Took,
    /// It changed, but not all the way: the app kept to its own limits.
    Partly,
    /// It kept the frame it had.
    Unchanged,
}

/// How far, in points, a frame may be from another and count as the same:
/// apps round to whole points, some to their content's units.
const SAME_FRAME: f64 = 1.0;

/// How long a call watches a window it just placed before it answers. The
/// watch after the answer goes on for 3 s and puts back one that leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watch {
    pub every: core::time::Duration,
    pub looks: u32,
}

impl Watch {
    /// For a window that something may move again.
    pub const LONG: Self = Self {
        every: core::time::Duration::from_millis(250),
        looks: 6,
    };
}

/// The looks in a row a window must be in its place before the call answers.
pub const STAYED: u32 = 2;

/// A window manager may lay a window out again right after the displays
/// changed, and an app that took its window off a display before may do so
/// again (#47): only then is the watch long. Otherwise nothing else moves
/// it, and the looks only confirm the move.
pub fn watch_placed(window_manager: bool, displays_just_changed: bool, left_before: bool) -> Watch {
    match (window_manager, displays_just_changed) {
        _ if left_before => Watch::LONG,
        (true, true) => Watch::LONG,
        (true, false) => Watch {
            looks: STAYED,
            ..Watch::LONG
        },
        (false, _) => Watch {
            every: core::time::Duration::from_millis(50),
            looks: STAYED,
        },
    }
}

/// What a write asking for `asked` did to a window at `before` that is at
/// `after` once it settled. All three are global frames in points.
pub fn frame_write(before: Rect, asked: Rect, after: Rect) -> FrameWrite {
    let same = |a: Rect, b: Rect| {
        [
            (a.x, b.x),
            (a.y, b.y),
            (a.width, b.width),
            (a.height, b.height),
        ]
        .iter()
        .all(|(p, q)| (p - q).abs() <= SAME_FRAME)
    };
    if same(after, asked) {
        FrameWrite::Took
    } else if same(after, before) {
        FrameWrite::Unchanged
    } else {
        FrameWrite::Partly
    }
}

/// What `place_window` does about a window's stacking once it is placed
/// (#342): a window the agent placed goes above its app's other windows on
/// the Agent Display, as a click on it would put it, so the agent's next
/// screenshot shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaiseStep {
    /// Its middle isn't on the display, or the window there is no longer
    /// its app's: it may be on the user's screen, where nothing of the
    /// agent's raises a window.
    NotOnDisplay,
    /// The user took it back meanwhile.
    Returned,
    /// It is the front-most of its app's windows there already.
    Front,
    /// Its app is the user's front app: a raise could make it the key
    /// window and take the user's typing.
    UserFront,
    /// The user's front app can't be read: no raise, as it may be this
    /// one.
    FrontUnknown,
    /// `AXRaise` it: that orders it front and activates nothing.
    Raise,
}

/// `order`: the normal windows on the display, front to back, as (window
/// id, pid). `window` of `pid` is the one placed; `user_front` the pid of
/// the user's front app.
pub fn raise_step(
    order: &[(u32, i32)],
    window: u32,
    pid: i32,
    user_front: Option<i32>,
) -> RaiseStep {
    if !order.iter().any(|&(w, p)| w == window && p == pid) {
        RaiseStep::NotOnDisplay
    } else if order.iter().find(|&&(_, p)| p == pid).map(|&(w, _)| w) == Some(window) {
        RaiseStep::Front
    } else if user_front.is_none() {
        RaiseStep::FrontUnknown
    } else if user_front == Some(pid) {
        RaiseStep::UserFront
    } else {
        RaiseStep::Raise
    }
}

/// A normal window on an Agent Display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stacked {
    pub window: u32,
    /// The app it belongs to; for a file panel, the one that asked for it.
    pub pid: i32,
    pub bounds: Rect,
    /// A window of macOS itself, which is for the user to see.
    pub system: bool,
    /// Another process draws its content, as a file panel's.
    pub hosted: bool,
}

/// What to do so that nothing but its own dialogs and panels covers a window
/// on the display (`bring_forward`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Forward {
    /// Nothing covers it, or it isn't on the display.
    Clear,
    /// Something covers it that stays where it is.
    Stuck,
    /// Raise these, in this order: it, then the windows of its app that stay
    /// above it.
    Raise(Vec<u32>),
}

/// The windows of `pid` above `window` that may go behind it: another
/// document, with the sheets and panels attached to that one. A dialog that
/// stands alone isn't among them, as it may be about `window`. `root` is the
/// window at the top of what one is attached to, itself if it stands alone;
/// `ordinary` tells a document from a dialog. Neither is asked while none of
/// the app's windows covers `window`.
pub fn apart(
    order: &[Stacked],
    window: u32,
    pid: i32,
    root: impl Fn(u32) -> Option<u32>,
    ordinary: impl Fn(u32) -> bool,
) -> Vec<u32> {
    let own: Vec<&Stacked> = order.iter().filter(|w| w.pid == pid).collect();
    let Some(at) = own.iter().position(|w| w.window == window) else {
        return Vec::new();
    };
    let (above, target) = (&own[..at], own[at]);
    if !above.iter().any(|w| w.bounds.intersects(&target.bounds)) {
        return Vec::new();
    }
    let Some(home) = root(window) else {
        return Vec::new();
    };
    let hosted = |id| own.iter().any(|w| w.window == id && w.hosted);
    above
        .iter()
        .map(|w| w.window)
        .filter(|&id| root(id).is_some_and(|top| top != home && !hosted(top) && ordinary(top)))
        .collect()
}

/// How `window` of `pid` comes in front of the other apps' windows, and of
/// its app's in `apart`, that cover it. `order` is front to back. Nothing
/// goes above a window of the user's front app or of macOS itself, and no
/// window of the user's front app is raised, nor any while that app can't be
/// read.
pub fn bring_forward(
    order: &[Stacked],
    window: u32,
    pid: i32,
    apart: &[u32],
    user_front: Option<i32>,
) -> Forward {
    let Some(at) = order
        .iter()
        .position(|w| w.window == window && w.pid == pid)
    else {
        return Forward::Clear;
    };
    let (above, target) = (&order[..at], order[at]);
    let stays_above = |w: &&Stacked| w.pid == pid && !apart.contains(&w.window);
    let others = || above.iter().filter(|w| !stays_above(w));
    if !others().any(|w| w.bounds.intersects(&target.bounds)) {
        return Forward::Clear;
    }
    let Some(user_front) = user_front.filter(|&front| front != pid) else {
        return Forward::Stuck;
    };
    let raised: Vec<&Stacked> = core::iter::once(&target)
        .chain(above.iter().rev().filter(stays_above))
        .collect();
    let stays = |w: &&Stacked| w.system || w.pid == user_front;
    if others()
        .filter(stays)
        .any(|w| raised.iter().any(|r| r.bounds.intersects(&w.bounds)))
    {
        return Forward::Stuck;
    }
    Forward::Raise(raised.iter().map(|w| w.window).collect())
}

/// Whether the user's focused window `user` goes above `window` again
/// before the agent sends that one home: it lies below it in `order`, the
/// normal windows on every screen, front to back, as an input to a window
/// orders it front across screens.
pub fn user_window_below(order: &[u32], window: u32, user: u32) -> bool {
    let at = |id| order.iter().position(|&w| w == id);
    matches!((at(window), at(user)), (Some(window), Some(user)) if window < user)
}

/// What `list_windows` says about a window of macOS itself that no one
/// placed on the display (`alerts::is_system_window`).
pub fn system_window_note(window: u32, app: &str) -> String {
    format!(
        "Window {window} ({app}) is a macOS system window that opened on this display; it isn't part of your task. Don't click, close or place it. If it covers what you need, call request_help so the user can deal with it."
    )
}

fn hosted_panel_window_message(
    id: i64,
    app: Option<&str>,
    holder: Option<Holder>,
    holder_label: Option<&str>,
) -> String {
    let named = match app {
        Some(app) if !app.is_empty() => format!(" ({app})"),
        _ => String::new(),
    };
    match holder {
        None => format!(
            "window {id}{named} is an open or save panel hosted out of process, which Accessibility cannot move; place_window moves document windows. Dismiss the panel or place the document window it belongs to"
        ),
        Some(Holder::Mine) => format!(
            "window {id}{named} is an open or save panel hosted out of process on {}, which Accessibility cannot move; dismiss it there or work on that display instead of calling place_window",
            holder_label.unwrap_or("one of your Agent Displays")
        ),
        Some(Holder::OtherSession) => format!(
            "window {id} is an open or save panel hosted out of process on {}, which another agent session holds. Accessibility cannot move a hosted panel, so place_window cannot bring it over",
            holder_label.unwrap_or("another Agent Display")
        ),
        Some(Holder::Review) => format!(
            "window {id}{named} is an open or save panel hosted out of process stranded on {}, an Agent Display whose session ended, waiting for review. Accessibility cannot move a hosted panel, so place_window cannot bring it over; review or dismiss the panel there",
            holder_label.unwrap_or("an Agent Display")
        ),
        Some(Holder::Unheld) => format!(
            "window {id}{named} is an open or save panel hosted out of process stranded on {}, an Agent Display no agent session uses. Accessibility cannot move a hosted panel, so place_window cannot bring it over; dismiss the panel there or open the app's document window",
            holder_label.unwrap_or("an Agent Display")
        ),
        Some(Holder::Other) => format!(
            "window {id} is an open or save panel hosted out of process on {}, a display this Agent Screen doesn't manage. Accessibility cannot move a hosted panel, so place_window cannot bring it over; dismiss it there",
            holder_label.unwrap_or("a display this Agent Screen doesn't manage")
        ),
    }
}

fn hosted_panel_app_message(
    name: &str,
    holder: Option<Holder>,
    holder_label: Option<&str>,
    plural: bool,
) -> String {
    match holder {
        None => format!(
            "{name}'s only window on the user's screen is an open or save panel hosted out of process, which Accessibility cannot move; place_window moves document windows. Dismiss the panel or ask the user to open its main window"
        ),
        Some(Holder::Mine) => format!(
            "{name}'s only window on {} is an open or save panel hosted out of process, which Accessibility cannot move; dismiss it there or open a document window",
            holder_label.unwrap_or("your Agent Displays")
        ),
        Some(Holder::OtherSession) => match holder_label {
            Some(label) if plural => format!(
                "{name}'s only windows on screen are open or save panels hosted out of process on {label}, which other agent sessions hold. Accessibility cannot move a hosted panel; wait for those sessions to dismiss them"
            ),
            Some(label) => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process on {label}, which another agent session holds. Accessibility cannot move a hosted panel; wait for that session to dismiss it"
            ),
            None => format!(
                "{name}'s only windows on screen are open or save panels hosted out of process on other Agent Displays, which other agent sessions hold. Accessibility cannot move a hosted panel; wait for those sessions to dismiss them"
            ),
        },
        Some(Holder::Review) => match holder_label {
            Some(label) if plural => format!(
                "{name}'s only windows on screen are open or save panels hosted out of process stranded on {label}, Agent Displays whose sessions ended, waiting for review. Accessibility cannot move a hosted panel; review or dismiss the panels there"
            ),
            Some(label) => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process stranded on {label}, an Agent Display whose session ended, waiting for review. Accessibility cannot move a hosted panel; review or dismiss the panel there"
            ),
            None => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process stranded on an Agent Display whose session ended, waiting for review. Accessibility cannot move a hosted panel; review or dismiss the panel there"
            ),
        },
        Some(Holder::Unheld) => match holder_label {
            Some(label) if plural => format!(
                "{name}'s only windows on screen are open or save panels hosted out of process stranded on {label}, Agent Displays no agent session uses. Accessibility cannot move a hosted panel; dismiss the panels there or open a document window"
            ),
            Some(label) => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process stranded on {label}, an Agent Display no agent session uses. Accessibility cannot move a hosted panel; dismiss the panel there or open a document window"
            ),
            None => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process stranded on an Agent Display no agent session uses. Accessibility cannot move a hosted panel; dismiss the panel there or open a document window"
            ),
        },
        Some(Holder::Other) => match holder_label {
            Some(label) if plural => format!(
                "{name}'s only windows on screen are open or save panels hosted out of process on {label}, displays this Agent Screen doesn't manage. Accessibility cannot move a hosted panel; dismiss the panels there"
            ),
            Some(label) => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process on {label}, a display this Agent Screen doesn't manage. Accessibility cannot move a hosted panel; dismiss the panel there"
            ),
            None => format!(
                "{name}'s only window on screen is an open or save panel hosted out of process on a display this Agent Screen doesn't manage. Accessibility cannot move a hosted panel; dismiss the panel there"
            ),
        },
    }
}

#[cfg(test)]
mod tests;
