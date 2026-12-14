//! Tools for finding and placing windows.

use super::parameters::{
    AtStepEndParam, DisplayIdParam, ExpectSecondsParam, InSecondsParam, PurposeParam, TurnParam,
};
use super::{PLAIN, READ_ONLY, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum WindowAccessActionParam {
    Grant,
    Revoke,
    Return,
    Status,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct WindowAccessParams {
    display_id: DisplayIdParam,
    action: WindowAccessActionParam,
    #[schemars(
        description = "For grant and revoke: app names or bundle ids, e.g. \"Safari\" or \"com.utmapp.UTM\"."
    )]
    apps: Option<Vec<String>>,
    #[schemars(
        description = "For grant: every app. For return: every Handover. revoke without apps takes back the whole grant."
    )]
    all: Option<bool>,
    #[schemars(description = "For return: the Handover to give back.")]
    window_id: Option<i64>,
    #[schemars(
        description = "The user's own words from this chat that tell you to do this; required for grant and return, quoted exactly. Agent Screen can't see the chat; it shows and records them."
    )]
    user_instruction: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct ListWindowsParams {
    display_id: DisplayIdParam,
    #[schemars(
        description = "List your apps' windows that opened off the display, and your windows that left it."
    )]
    strays: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct PlaceWindowParams {
    display_id: DisplayIdParam,
    #[schemars(
        description = "The window to move: a stray, the user's (on their screen or on a display no session uses), one on another of your displays, another session's (it moves by turn), or one already here."
    )]
    window_id: Option<i64>,
    #[schemars(
        description = "Instead of window_id: the app whose front window to move, by name or bundle id, e.g. \"UTM\" or \"com.utmapp.UTM\"."
    )]
    app: Option<String>,
    #[schemars(description = "Left edge in screenshot pixels from the display's left edge.")]
    x: Option<f64>,
    #[schemars(description = "Top edge in screenshot pixels from the display's top edge.")]
    y: Option<f64>,
    #[schemars(description = "Width in screenshot pixels.")]
    width: Option<f64>,
    #[schemars(description = "Height in screenshot pixels.")]
    height: Option<f64>,
    #[schemars(
        description = "How long to wait for the user to answer a request for one of their windows, or for another session's window, 1 to 600. Default 120.",
        range(min = 1.0, max = 600.0)
    )]
    timeout_seconds: Option<f64>,
    #[schemars(
        description = "The user's own words from this chat that tell you to take this window, quoted exactly. Agent Screen can't see the chat; it shows and records them."
    )]
    user_instruction: Option<String>,
    #[schemars(
        description = "Your state for this window once the call ends: use, free or done. See set_disposition."
    )]
    turn: Option<TurnParam>,
    purpose: Option<PurposeParam>,
    expect_seconds: Option<ExpectSecondsParam>,
    in_seconds: Option<InSecondsParam>,
    at_step_end: Option<AtStepEndParam>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool::<WindowAccessParams>(
            "window_access",
            "Use the user's windows on their word",
            &[
                "Act on what the user told you in this chat about their windows, quoting their words in user_instruction.",
                "Agent Screen can't check them: use it only for an explicit instruction.",
                "grant lets this session take the user's windows of the named apps, or of every app with all: true, by",
                "place_window without a request card, onto any of its displays. It lasts until revoke, until this session",
                "has no display left, or until its connection closes. It pauses on a display while the user controls it,",
                "never covers a window on another agent's display, and skips a window the user took back until they tell",
                "you to take it again. revoke takes back the grant, or the apps named. return gives Handovers back,",
                "never your own windows. return and status cover display_id only. Every action returns the status.",
            ],
            PLAIN,
        ),
        tool::<ListWindowsParams>(
            "list_windows",
            "List windows on the display",
            &[
                "List app windows on the display, front to back, with ids and bounds in screenshot pixels; scale is",
                "screenshot pixels per point. origin says how a window got here; disposition is your set_disposition",
                "verdict or null. offDisplay: true means the window is yours but not on the display: call place_window.",
                "offScreen means the window is yours and open but shows nowhere: minimized, hidden (its app is hidden) or",
                "otherSpace (on a macOS Space the display isn't showing); the note says what to do.",
                "With strays: true it lists instead your apps' windows that opened off the display, and your windows that left it.",
                "On a virtual Agent Display it never lists the user's windows (call place_window to ask for one); on a User Display it lists the windows on that physical screen.",
                "On a phone, its screen is window 1, and apps lists the package or bundle ids launch_app takes.",
            ],
            READ_ONLY,
        ),
        tool::<PlaceWindowParams>(
            "place_window",
            "Place a window on the display",
            &[
                "Move a window onto the display, by window_id or by app name or bundle id. A window of an app launch_app",
                "started for you moves at once (ids from list_windows with strays: true), and so does one from another of",
                "your displays. A window another agent session has moves to you when that session is done with it, has marked",
                "it free, or has not used it for 30 s; until then the call waits up to timeout_seconds and answers window_pending.",
                "If the window is moving to your display then, or has just arrived, window_pending says so and gives its window_id: in about 3 s call place_window again with that window_id and your other arguments (display_id, x, y, width, height), which returns once the window is yours and applies x, y, width and height, or puts you back in line if the move failed.",
                "Nobody asks the user. Any other window is the user's, also one on a display no agent session uses, such as",
                "one the user made: Agent Screen moves it or asks the user on a card itself, as the user's Autonomy Mode allows,",
                "and the call waits up to timeout_seconds; handed over, it is on the display as a Handover. When the user told you in this",
                "chat to take that window, pass their words as user_instruction and it moves without asking; so does a",
                "window of an app under window_access. Start GUI apps with launch_app, not open -a, so their windows come",
                "here without asking; their new windows usually follow by themselves.",
                "x, y, width and height set the frame in screenshot pixels from the display's top-left corner, as list_windows",
                "reports bounds; each one left out keeps the window's own. Pass a window_id already on the display to move",
                "or resize it there. For a window already on this display, no frame arguments leaves its frame unchanged.",
                "An explicit frame stays below the reserved menu bar strip, and the result's window is the frame the window ended with.",
            ],
            PLAIN,
        ),
    ]
}
