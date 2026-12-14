//! Tools for apps: notes, launching and window turns.

use super::parameters::{
    at_step_end_schema, display_id, in_seconds_schema, object, purpose_schema,
};
use super::{Hints, OPEN_WORLD, PLAIN, tool};
use serde_json::{Value, json};

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool(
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
            object(
                json!({
                    "action": { "type": "string", "enum": ["get", "list", "set", "append", "delete", "reset"], "description": "get one app's note, list every note, set or append to one, delete it, or reset it to the built-in note." },
                    "bundle_id": { "type": "string", "description": "The app's bundle id, such as com.tencent.WeWorkMac. Required except for list." },
                    "note": { "type": "string", "description": "For set and append: the text, as short lines of UI tips." }
                }),
                &["action"],
            ),
            PLAIN,
        ),
        tool(
            "launch_app",
            "Launch an app on the display",
            &[
                "Open an app in the background and put its new window on the display. If the app is already running,",
                "Agent Screen asks it for a new window and moves only that one, never a window of the user's.",
                "open opens a URL or file in the window. For a running app that can't open a new window, such as System Settings,",
                "a URL opens in its window once every window of the app is on your display (place_window first).",
                "arguments or environment start a new instance of the app with them,",
                "as a development build needs. Google Chrome starts as a separate instance for agents, on a profile every agent",
                "session shares, which keeps its sign-ins and has none of the user's. Another Chromium browser the user runs",
                "opens in their own process, and the result says shared: true with a note. For a separate profile in a browser",
                "the user doesn't run, pass arguments such as --user-data-dir=/tmp/profile. It does not reuse the user's existing login session:",
                "ask the user before making one or signing in.",
                "On a phone, app is a package or bundle id (list_windows lists them), and open alone opens a URL in its default app.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "app": { "type": "string", "description": "App name (\"Safari\", \"Finder\"), bundle id (\"com.apple.Safari\") or the absolute path of an .app bundle (\"/tmp/build/MyApp.app\"). Required, except on a phone with open." },
                    "open": { "type": "string", "description": "A URL (https://…, file://…) or a file path starting with / or ~/ to open in the app. Relative paths are refused." },
                    "arguments": { "type": "array", "items": { "type": "string" }, "description": "Command-line arguments for a new instance of the app, passed as given." },
                    "environment": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Environment variables for a new instance of the app." }
                }),
                &["display_id"],
            ),
            OPEN_WORLD,
        ),
        tool(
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
            object(
                json!({
                    "display_id": display_id(),
                    "window_id": { "type": "integer", "description": "A window on the display, from list_windows. Required with disposition." },
                    "disposition": { "type": "string", "enum": ["keep", "close"], "description": "keep or close." },
                    "turn": { "type": "string", "enum": ["use", "free", "done"], "description": "use, free or done." },
                    "purpose": purpose_schema(),
                    "in_seconds": in_seconds_schema(),
                    "at_step_end": at_step_end_schema()
                }),
                &["display_id"],
            ),
            Hints {
                idempotent: true,
                ..PLAIN
            },
        ),
    ]
}
