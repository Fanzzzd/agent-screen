//! Tools for apps: notes, launching and window turns.

use super::super::args::opt_whole_i64;
use super::parameters::{AtStepEndParam, DisplayIdParam, InSecondsParam, PurposeParam, TurnParam};
use super::{Hints, OPEN_WORLD, PLAIN, tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::AsRefStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum AppNotesActionParam {
    Get,
    List,
    Set,
    Append,
    Delete,
    Reset,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct AppNotesParams {
    /// get one app's note, list every note, set or append to one, delete it, or reset it to the built-in note.
    pub(crate) action: AppNotesActionParam,
    /// The app's bundle id, such as com.tencent.WeWorkMac. Required except for list.
    pub(crate) bundle_id: Option<String>,
    /// For set and append: the text, as short lines of UI tips.
    pub(crate) note: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct LaunchAppParams {
    /// The display to open on. Without it, the app opens on this session's own display, made at the default size if there is none.
    pub(crate) display_id: Option<DisplayIdParam>,
    /// App name ("Safari", "Finder"), bundle id ("com.apple.Safari") or the absolute path of an .app bundle ("/tmp/build/MyApp.app"). Required, except on a phone with open.
    pub(crate) app: Option<String>,
    /// A URL (https://…, file://…) or a file path starting with / or ~/ to open in the app. Relative paths are refused.
    pub(crate) open: Option<String>,
    /// Command-line arguments for a new instance of the app, passed as given.
    pub(crate) arguments: Option<Vec<String>>,
    /// Environment variables for a new instance of the app.
    pub(crate) environment: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::AsRefStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum DispositionParam {
    Keep,
    Close,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct SetDispositionParams {
    pub(crate) display_id: DisplayIdParam,
    /// A window on the display, from list_windows. Required with disposition.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) window_id: Option<i64>,
    /// keep or close.
    pub(crate) disposition: Option<DispositionParam>,
    pub(crate) turn: Option<TurnParam>,
    pub(crate) purpose: Option<PurposeParam>,
    pub(crate) in_seconds: Option<InSecondsParam>,
    pub(crate) at_step_end: Option<AtStepEndParam>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool::<AppNotesParams>(
            "app_notes",
            "Read or record notes on operating an app",
            &[
                "Notes on operating one Mac app, kept per bundle id (such as com.apple.Safari) on this Mac for every agent session:",
                "which controls answer background input, shortcuts, workarounds and the steps that worked.",
                "launch_app, place_window and a session's first get_window_state of an app already include its note (appNote), once per session;",
                "call get for another app, or list for every app's note.",
                "After you find what works in an app, or what fails, record it: append adds the lines the note lacks, set replaces the note.",
                "Keep notes short and general, at most 2048 bytes per app. A note may be stale: check it against the screen and fix it with set.",
                "Never store chat messages, document text, people's names or other personal data, or credentials.",
                "delete removes an app's note (a built-in note stays off until reset); reset restores the note Agent Screen ships, if any.",
            ],
            PLAIN,
        ),
        tool::<LaunchAppParams>(
            "launch_app",
            "Launch an app on the display",
            &[
                "Open an app in the background and put its new window on the display. The reply has a screenshot of the display with the window,",
                "and, when you gave no display_id, display: what create_display returns. If the app is already running,",
                "Agent Screen asks it for a new window and moves only that one, never a window of the user's.",
                "open opens a URL or file in the window. For a running app that can't open a new window, such as System Settings,",
                "a URL opens in its window once every window of the app is on your display (place_window first).",
                "arguments or environment start a new instance of the app with them,",
                "as a development build needs. Google Chrome starts as a separate instance for agents, on a profile every agent",
                "session shares, which keeps its sign-ins and has none of the user's. Another Chromium browser the user runs",
                "opens in their own process, and the result says shared: true with a note. For a separate profile in a browser",
                "the user doesn't run, pass arguments such as --user-data-dir=/tmp/profile. It does not reuse the user's existing login session:",
                "ask the user before making one or signing in.",
                "On Android or iOS Simulator, app is a package or bundle id (list_windows lists them), and open alone opens a URL in its default app.",
            ],
            OPEN_WORLD,
        ),
        tool::<SetDispositionParams>(
            "set_disposition",
            "Keep or close a window when the display goes",
            &[
                "Say what should happen to one of your windows when the user dismisses this display: keep it for the user",
                "to review (a result page, a filled form) or close it (scratch windows). Set it as soon as you know and",
                "change it any time; your session may end without warning. The user has the final say. Windows the user",
                "handed over always go back to them, whatever you choose.",
                "turn says what you need of a window another agent session may want, here or on any call that names it",
                "(on computer, for every window on the display): done when you have finished with it, free when you only",
                "watch it and others may take it between your steps (it comes back to you), use to take that back. With no",
                "turn a window is yours while you use it and may be taken after 30 s without a call; it comes back.",
                "Without window_id, turn covers every window on the display. Pass purpose (<=40 chars) to declare what you are doing,",
                "and in_seconds or at_step_end with turn: free to promise waiting peers when you will yield.",
            ],
            Hints {
                idempotent: true,
                ..PLAIN
            },
        ),
    ]
}
