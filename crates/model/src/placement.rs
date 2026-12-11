//! How `place_window` finds the window an agent names, and what it says
//! when it finds none (#133). An agent named WeCom by its process name,
//! 企业微信, and by its bundle id, while place_window compared only the
//! window list's owner name, "WeCom", and every answer was the same
//! `not_found`.

use crate::model::Rect;

/// An app as an agent named it for place_window, with the bundle id that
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

/// Why a window that exists isn't on screen (#221). place_window and
/// launch_app bring every kind onto the display themselves, with no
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
    pub fn of(listed: bool, minimized: bool, app_hidden: bool, spaces: i32) -> PutAway {
        match (listed, spaces) {
            (true, _) if app_hidden => PutAway::Hidden,
            (true, _) if minimized => PutAway::Minimized,
            (_, 0) => PutAway::Closed,
            (_, n) if n > 0 => PutAway::OtherSpace,
            _ => PutAway::Unknown,
        }
    }

    /// Whether the user's Give list offers it as one that comes out of the
    /// Dock unseen: only a minimized window.
    pub fn comes_out(self) -> bool {
        matches!(self, PutAway::Minimized)
    }

    /// Whether an agent's place_window brings this window itself onto the
    /// display (`bring_out::plan`, `windows::recover_if`): minimized,
    /// hidden with its app, or on another Space. A closed window reopens
    /// through its app instead.
    pub fn recoverable(self) -> bool {
        matches!(
            self,
            PutAway::Minimized | PutAway::Hidden | PutAway::OtherSpace
        )
    }

    /// The more telling of two answers for an app's windows: one place_window
    /// could bring out, then another Space, then a closed window.
    pub fn rank(self) -> u8 {
        match self {
            PutAway::Minimized => 0,
            PutAway::Hidden => 1,
            PutAway::OtherSpace => 2,
            PutAway::Closed => 3,
            PutAway::Unknown => 4,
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
    /// On another Agent Display, which `Holder` has.
    OnAgentDisplay(Holder),
}

/// Who has the Agent Display a window place_window didn't offer is on. A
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
    /// place_window takes or asks for them as the Autonomy Mode allows
    /// (ADR 0017, amended 2026-12-11).
    Unheld,
    /// A display this app doesn't hold: a spare, or another Agent Screen
    /// instance's display.
    Other,
}

/// What place_window does next for a window on a display that `holder`
/// has, in the words of the replies that name it. Never "ask the user":
/// place_window opens the card itself when the user's word is needed.
const NEXT_FOR_USERS: &str = "Call place_window again: Agent Screen moves the window to your display or asks the user for it on a card, as the user's Autonomy Mode allows";
const NEXT_FOR_SESSION: &str = "Call place_window again: another session's document window comes to you by Window Turn (read turns in the reply)";

impl Holder {
    /// The name replies give the holder, as in launch_app's `windowsOn`.
    pub fn tag(self) -> &'static str {
        match self {
            Holder::Mine => "mine",
            Holder::OtherSession => "otherSession",
            Holder::Review => "review",
            Holder::Unheld => "unheld",
            Holder::Other => "other",
        }
    }

    /// The holder to name for an app's windows on displays with these
    /// holders: the session's own display first, since place_window moves
    /// a window from there, then a Review Display or one no session holds,
    /// since place_window takes or asks for their windows, and another
    /// session only when every display is one.
    pub fn of_all(holders: impl IntoIterator<Item = Holder>) -> Holder {
        let holders: Vec<Holder> = holders.into_iter().collect();
        if holders.contains(&Holder::Mine) {
            Holder::Mine
        } else if holders.contains(&Holder::Review) {
            Holder::Review
        } else if holders.contains(&Holder::Unheld) {
            Holder::Unheld
        } else if !holders.is_empty() && holders.iter().all(|h| *h == Holder::OtherSession) {
            Holder::OtherSession
        } else {
            Holder::Other
        }
    }
}

/// The `not_found` message for window `id`.
pub fn no_window(id: i64, sighting: &WindowSighting) -> String {
    no_window_named(id, sighting, None)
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

/// What place_window knows of an app no window it could offer matched.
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
    /// Its document window is on this display already.
    OnThisDisplay { window_id: u32 },
    /// Its document windows on screen are on other Agent Displays, which
    /// `Holder` has.
    OnAgentDisplay(Holder),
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
/// place_window called a Dia window that had moved and resized rejected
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
    /// AXRaise it: that orders it front and activates nothing.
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

/// What `list_windows` says about a window of macOS itself that no one
/// placed on the display (`alerts::is_system_window`).
pub fn system_window_note(window: u32, app: &str) -> String {
    format!(
        "Window {window} ({app}) is a macOS system window that opened on this display; it isn't part of your task. Don't click, close or place it. If it covers what you need, call request_help so the user can deal with it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_window_note_names_the_window_and_request_help() {
        let note = system_window_note(5, "Problem Reporter");
        assert!(note.contains("request_help") && note.contains("Window 5"));
    }

    #[test]
    fn a_placed_window_rises_above_its_own_apps_windows_on_the_display() {
        // The main window 1 in front of the child 2, both of pid 7; another
        // app's window 9 in front of both.
        let order = [(9, 8), (1, 7), (2, 7)];
        assert_eq!(raise_step(&order, 2, 7, Some(9)), RaiseStep::Raise);
        assert_eq!(raise_step(&order, 2, 7, Some(8)), RaiseStep::Raise);
        // In front of its app's windows already: another app's window
        // above it is not its sibling.
        assert_eq!(raise_step(&order, 1, 7, None), RaiseStep::Front);
        // Not on the display: on the user's screen, never raised.
        assert_eq!(raise_step(&order, 3, 7, None), RaiseStep::NotOnDisplay);
        assert_eq!(raise_step(&[], 3, 7, None), RaiseStep::NotOnDisplay);
        // The user is in that app: their key window stays theirs.
        assert_eq!(raise_step(&order, 2, 7, Some(7)), RaiseStep::UserFront);
        // Alone on the display.
        assert_eq!(raise_step(&[(2, 7)], 2, 7, Some(7)), RaiseStep::Front);
        // The front app can't be read: fail closed.
        assert_eq!(raise_step(&order, 2, 7, None), RaiseStep::FrontUnknown);
        // The window number now belongs to another app's window.
        assert_eq!(raise_step(&order, 2, 6, Some(8)), RaiseStep::NotOnDisplay);
    }

    #[test]
    fn a_frame_write_is_judged_by_the_frame_after_it() {
        let before = Rect::new(38.0, 38.0, 1281.0, 772.0);
        let asked = Rect::new(0.0, 30.0, 960.0, 770.0);
        assert_eq!(frame_write(before, asked, asked), FrameWrite::Took);
        // Rounded by the app.
        assert_eq!(
            frame_write(before, asked, Rect::new(0.0, 30.5, 960.0, 769.0)),
            FrameWrite::Took
        );
        // Moved and resized, but kept a minimum height: #167's Dia window.
        assert_eq!(
            frame_write(before, asked, Rect::new(0.0, 30.0, 960.0, 790.0)),
            FrameWrite::Partly
        );
        // Moved only.
        assert_eq!(
            frame_write(before, asked, Rect::new(0.0, 30.0, 1281.0, 772.0)),
            FrameWrite::Partly
        );
        assert_eq!(frame_write(before, asked, before), FrameWrite::Unchanged);
        // Asked for the frame it had: that is taking it.
        assert_eq!(frame_write(before, before, before), FrameWrite::Took);
    }

    #[test]
    fn an_app_is_named_by_its_owner_its_name_or_its_bundle_id() {
        let wecom = |wanted| {
            NamedApp::new(wanted, None).is_app(
                "WeCom",
                Some("企业微信"),
                Some("com.tencent.WeWorkMac"),
            )
        };
        for wanted in [
            "WeCom",
            "wecom",
            "企业微信",
            "com.tencent.weworkmac",
            " WeCom ",
        ] {
            assert!(wecom(wanted), "{wanted}");
        }
        for wanted in ["WeWork", "", "  ", "com.tencent"] {
            assert!(!wecom(wanted), "{wanted}");
        }
        assert!(NamedApp::new("Field", None).is_owner("Field"));
        assert!(!NamedApp::new("企业微信", None).is_owner("WeCom"));
    }

    #[test]
    fn a_path_or_installed_name_matches_by_the_bundle_id_it_resolved_to() {
        let by_path = NamedApp::new(
            "/tmp/e2e/Field.app",
            Some("app.agentscreen.e2e.field".into()),
        );
        assert!(by_path.is_app("Field", Some("Field"), Some("app.agentscreen.e2e.Field")));
        assert!(!by_path.is_app("Other", Some("Other"), Some("com.example.other")));
        assert!(
            !by_path.is_app("Field", Some("Field"), None),
            "no bundle id to compare"
        );
    }

    #[test]
    fn a_window_off_screen_is_named_for_why_it_is() {
        use PutAway::*;
        // Accessibility lists a minimized window, and a hidden app's.
        assert_eq!(PutAway::of(true, true, false, 1), Minimized);
        assert_eq!(PutAway::of(true, true, true, 1), Hidden);
        assert_eq!(PutAway::of(true, false, true, -1), Hidden);
        // It doesn't list one on another Space, or one the app ordered out.
        assert_eq!(PutAway::of(false, false, false, 1), OtherSpace);
        assert_eq!(PutAway::of(false, false, false, 0), Closed);
        assert_eq!(PutAway::of(false, false, true, 0), Closed);
        assert_eq!(PutAway::of(false, false, false, -1), Unknown);
        assert!(Minimized.comes_out() && !Hidden.comes_out());
        assert!(!OtherSpace.comes_out() && !Closed.comes_out() && !Unknown.comes_out());
        assert!(Minimized.recoverable() && Hidden.recoverable() && OtherSpace.recoverable());
        assert!(!Closed.recoverable() && !Unknown.recoverable());
        assert!(Minimized.rank() < OtherSpace.rank() && OtherSpace.rank() < Closed.rank());
    }

    #[test]
    fn each_not_found_says_what_was_searched_or_where_the_window_is() {
        let unknown = no_app_window("WeWork", &AppSighting::Unknown);
        assert!(unknown.contains("\"WeWork\"") && unknown.contains("bundle id"));
        assert!(
            !unknown.contains("is running"),
            "claims only what it checked"
        );
        let name = || "企业微信".to_string();
        let closed = no_app_window("企业微信", &AppSighting::NoWindow { name: name() });
        assert!(closed.starts_with("企业微信 is running"));
        // #162, #413: place_window reopened it itself; the text says it failed.
        assert!(closed.contains("closed") && closed.contains("reopening"));
        let away = |why| no_app_window("企业微信", &AppSighting::PutAway { name: name(), why });
        assert_eq!(away(PutAway::Closed), closed);
        assert!(away(PutAway::Minimized).contains("minimized to the Dock"));
        assert!(away(PutAway::Hidden).contains("is hidden"));
        assert!(away(PutAway::OtherSpace).contains("another macOS Space"));
        assert!(!away(PutAway::OtherSpace).contains("minimized"));
        let panels = no_app_window("企业微信", &AppSighting::OnlyPanels { name: name() });
        assert!(panels.contains("panels or dialogs") && !panels.contains("none of its windows"));
        assert!(
            no_app_window("Field", &AppSighting::OnThisDisplay { window_id: 9 })
                .contains("window_id")
        );
        assert!(
            no_app_window("UTM", &AppSighting::NotRunning { name: "UTM".into() })
                .contains("launch_app")
        );
        assert!(no_window(7, &WindowSighting::Gone).starts_with("no window has id 7"));
        assert!(no_window(7, &WindowSighting::OffScreen(PutAway::Minimized)).contains("Dock"));
        assert!(
            no_window(7, &WindowSighting::OffScreen(PutAway::OtherSpace))
                .contains("another macOS Space")
        );
        assert!(no_window(7, &WindowSighting::OffScreen(PutAway::Closed)).contains("is closed"));
        let other = no_window(7, &WindowSighting::OnAgentDisplay(Holder::OtherSession));
        assert!(other.starts_with("window 7 is on another Agent Display"));
        assert!(
            no_window(
                7,
                &WindowSighting::NotDocument {
                    app: "WeCom".into()
                }
            )
            .starts_with("window 7 (WeCom) is a panel")
        );
    }

    #[test]
    fn only_a_display_another_session_holds_is_blamed_on_one() {
        use Holder::*;
        assert_eq!(Holder::of_all([OtherSession, OtherSession]), OtherSession);
        assert_eq!(Holder::of_all([OtherSession, Review]), Review);
        assert_eq!(Holder::of_all([OtherSession, Other]), Other);
        assert_eq!(Holder::of_all([]), Other);
        assert_eq!(Holder::of_all([OtherSession, Review, Mine]), Mine);
        for text in [
            no_app_window("Field", &AppSighting::OnAgentDisplay(Mine)),
            no_window(7, &WindowSighting::OnAgentDisplay(Mine)),
        ] {
            assert!(
                text.contains("of your") || text.contains("your other"),
                "{text}"
            );
            assert!(!text.contains("session holds"), "{text}");
        }
        assert!(!no_window(7, &WindowSighting::OnAgentDisplay(Mine)).contains("operating"));
        for holder in [Review, Other] {
            let app = no_app_window("WeCom", &AppSighting::OnAgentDisplay(holder));
            let window = no_window(7, &WindowSighting::OnAgentDisplay(holder));
            for text in [&app, &window] {
                assert!(!text.contains("session holds"), "{text}");
                assert!(!text.contains("sessions hold"), "{text}");
                assert!(text.contains("place_window again"), "{text}");
            }
        }
        // #161: the session's own ended display, waiting for review.
        assert!(
            no_app_window("WeCom", &AppSighting::OnAgentDisplay(Review))
                .contains("waiting for the user to review it")
        );
        assert!(
            no_app_window("WeCom", &AppSighting::OnAgentDisplay(OtherSession))
                .contains("other agent sessions hold")
        );
        let named = no_window_named(
            7,
            &WindowSighting::OnAgentDisplay(OtherSession),
            Some("Codex · Check logs"),
        );
        assert!(named.contains("Codex · Check logs"), "{named}");
        let named_app = no_app_window_named(
            "Chrome",
            &AppSighting::OnAgentDisplay(Review),
            Some(("Claude Code · Docs", 1)),
        );
        assert!(named_app.contains("Claude Code · Docs"), "{named_app}");
        let joined = join_holder_labels([
            "Codex · Check logs",
            "Claude Code · Docs",
            "Codex · Check logs",
        ]);
        assert_eq!(
            joined.as_ref().map(|(s, c)| (s.as_str(), *c)),
            Some(("Codex · Check logs and Claude Code · Docs", 2))
        );
        let multi = no_app_window_named(
            "Chrome",
            &AppSighting::OnAgentDisplay(OtherSession),
            joined.as_ref().map(|(s, c)| (s.as_str(), *c)),
        );
        assert!(
            multi.contains("Codex · Check logs and Claude Code · Docs"),
            "{multi}"
        );
        assert!(multi.contains("other agent sessions hold"), "{multi}");

        // L4: a single holder whose task title contains " and " is still singular.
        let single_with_and = join_holder_labels(["Claude Code · Search and replace"]);
        let msg_and = no_app_window_named(
            "Chrome",
            &AppSighting::OnAgentDisplay(OtherSession),
            single_with_and.as_ref().map(|(s, c)| (s.as_str(), *c)),
        );
        assert!(
            msg_and.contains("which another agent session holds"),
            "{msg_and}"
        );
    }

    /// 2026-12-11: WeChat sat on a display the user made with Peek's +,
    /// and place_window told the agent "isn't yours. Ask the user to bring
    /// one to their screen". The agent gave up and called it closed.
    /// place_window opens the card itself, so no answer about a window it
    /// can take or ask for sends the agent to the user.
    #[test]
    fn a_window_place_window_can_take_or_ask_for_never_sends_the_agent_to_the_user() {
        use Holder::*;
        assert_eq!(Holder::of_all([OtherSession, Unheld]), Unheld);
        assert_eq!(Holder::of_all([Unheld, Review]), Review);
        assert_eq!(Holder::of_all([Unheld, Mine]), Mine);
        assert_eq!(Holder::of_all([Unheld, Other]), Unheld);
        for holder in [Unheld, Review, OtherSession] {
            let label = Some(("Agent Screen 1", 1));
            for text in [
                no_app_window("WeChat", &AppSighting::OnAgentDisplay(holder)),
                no_app_window_named("WeChat", &AppSighting::OnAgentDisplay(holder), label),
                no_window(7, &WindowSighting::OnAgentDisplay(holder)),
                no_window_named(
                    7,
                    &WindowSighting::OnAgentDisplay(holder),
                    Some("Agent Screen 1"),
                ),
            ] {
                for banned in ["Ask the user", "ask the user", "isn't yours", "closed."] {
                    assert!(!text.contains(banned), "{text:?} contains {banned:?}");
                }
                assert!(text.contains("Call place_window again"), "{text}");
            }
        }
        let unheld = no_app_window_named(
            "WeChat",
            &AppSighting::OnAgentDisplay(Unheld),
            Some(("Agent Screen 1", 1)),
        );
        assert!(
            unheld.contains("Agent Screen 1, an Agent Display no agent session uses"),
            "{unheld}"
        );
        assert!(unheld.contains("Autonomy Mode"), "{unheld}");
        let held = no_window(7, &WindowSighting::OnAgentDisplay(OtherSession));
        assert!(
            held.contains("Window Turn") && !held.contains("asks the user"),
            "{held}"
        );
    }

    #[test]
    fn no_off_screen_answer_asks_the_user_to_bring_a_window_up() {
        let name = || "WeChat".to_string();
        let mut texts = vec![no_app_window(
            "WeChat",
            &AppSighting::NoWindow { name: name() },
        )];
        for why in [
            PutAway::Minimized,
            PutAway::Hidden,
            PutAway::Closed,
            PutAway::OtherSpace,
            PutAway::Unknown,
        ] {
            texts.push(no_app_window(
                "WeChat",
                &AppSighting::PutAway { name: name(), why },
            ));
            texts.push(no_window(806, &WindowSighting::OffScreen(why)));
        }
        for text in texts {
            for banned in [
                "Ask the user",
                "ask the user",
                "Dock icon",
                "request_help",
                "Space they are on",
                "click it in the Dock",
                "show the app",
            ] {
                assert!(!text.contains(banned), "{text:?} contains {banned:?}");
            }
        }
    }
}
