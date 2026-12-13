//! Tools that create, attach to, end and record displays.

use super::parameters::{
    display_id, expect_seconds_schema, object, purpose_schema, user_instruction,
};
use super::{Hints, PLAIN, always_load, tool};
use serde_json::{Value, json};

pub(super) fn tools() -> Vec<Value> {
    vec![
        always_load(tool(
            "create_display",
            "Create Agent Display",
            &[
                "Get a private virtual display for this session to operate GUI apps on, without touching the user's screen,",
                "cursor or keyboard. Call it when a task needs a screen: to open, operate, test or screenshot a Mac app or a",
                "web page, in place of open -a, AppleScript, System Events or screencapture. Calling it again returns the same display, and so",
                "does a call from a subagent of this session: let one subagent do all the GUI work.",
                "Every tool takes the returned display_id, valid until end_display or until this session ends.",
                "The result includes preview_url, a local read-only link to watch the display: give preview_url to the user.",
                "width and height are in points; scale is screenshot pixels per point. Every other tool uses screenshot pixels.",
                "Put windows on it with launch_app or place_window, then operate it with computer.",
            ],
            object(
                json!({
                    "title": { "type": "string", "description": "Short task title shown to the user, e.g. \"Book flights\". Give each of the session's displays its own." },
                    "new": { "type": "boolean", "description": "Make another display instead of returning the latest. Each one makes the whole Mac reconfigure its screens: only when the task needs two at once. At most 4 per session." },
                    "width": { "type": "integer", "minimum": 640, "maximum": 2560, "description": "Width in points, 640 to 2560. Default 1280. A wider display's screenshots are scaled down to fit the image limit." },
                    "height": { "type": "integer", "minimum": 480, "maximum": 1600, "description": "Height in points, 480 to 1600. Default 800." }
                }),
                &[],
            ),
            PLAIN,
        )),
        tool(
            "use_display",
            "Attach to the user's screen or a phone",
            &[
                "Attach to one of the user's physical displays (main or external) when a task must happen on their own screen,",
                "such as clicking a macOS permission dialog, menu bar item, or window that cannot move.",
                "Defaults to the main screen; pass screen (\"main\" or part of a screen's name) or screen_id to pick another.",
                "Every successful reply includes screens (all active physical displays with screen_id, name, is_main, width, height, attached).",
                "Requires the user to enable \"Allow agents on your screens\" in Agent Screen Settings or the menu bar.",
                "width and height are in points; scale is screenshot pixels per point. Coordinates cover the full screen including the menu bar.",
                "Pointer, keyboard, and mutating act_on_element actions use real input through the Input Queue under Autonomy Mode.",
                "Prefer create_display for isolated background GUI work; call end_display to detach without closing or moving any window.",
                "With phone, attach instead to a phone connected to this Mac: an Android device or emulator (ADB), an iPhone over USB",
                "(WebDriverAgent), iPhone Mirroring or a booted iOS Simulator. The reply has display_kind phone, a screenshot, and phones,",
                "every connected phone. computer, get_window_state, act_on_element, launch_app, request_help, request_control,",
                "wait_for_control and end_display then take its display_id; input goes straight to the phone, never through the user's",
                "pointer or keyboard, and needs no \"Allow agents on your screens\". The user may be asked on a card first.",
            ],
            object(
                json!({
                    "screen": { "type": "string", "description": "\"main\" (default) or part of a physical display's name, such as \"Studio Display\" or \"Built-in\". Omit if passing screen_id." },
                    "screen_id": { "type": "integer", "description": "Exact physical screen_id from a previous use_display reply's screens list. Omit if passing screen." },
                    "phone": { "type": "string", "description": "Attach to a connected phone: \"any\" when one is connected, its phone_id or part of its name from phones, or a platform (android, ios_usb, iphone_mirroring, ios_simulator). Not with screen or screen_id." },
                    "user_instruction": user_instruction("operate this phone"),
                    "reason": { "type": "string", "description": "With phone: a short reason the user sees if they are asked." },
                    "timeout_seconds": { "type": "number", "minimum": 5, "maximum": 300, "description": "With phone: seconds to wait for the user's answer if they are asked. Default 60." },
                    "title": { "type": "string", "description": "Short task title shown to the user while attached." },
                    "purpose": purpose_schema(),
                    "expect_seconds": expect_seconds_schema()
                }),
                &[],
            ),
            PLAIN,
        ),
        tool(
            "end_display",
            "End Agent Display",
            &[
                "Finish with the display. It accepts no more input and its display_id stops working.",
                "On a virtual Agent Display, windows the user handed over go back to them, remaining windows wait for review (give each a set_disposition first), and an empty display closes.",
                "On a physical User Display, it detaches without closing or moving any window. On a phone, it detaches and closes nothing.",
                "Your other displays, if any, go on.",
            ],
            object(json!({ "display_id": display_id() }), &["display_id"]),
            Hints {
                destructive: true,
                ..PLAIN
            },
        ),
        tool(
            "record_display",
            "Record the display to video",
            &[
                "start records the display to an MP4 in ~/Movies/Agent Screen, with a timeline beside it: one JSON line per",
                "action you take and per Takeover, each with t, its seconds into the video. stop finishes both and returns",
                "their paths, and under sound which apps are heard: only an app whose every window is on your display.",
                "A recording also stops when the display ends, and after 30 minutes. The user sees that the display is being recorded.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "action": { "type": "string", "enum": ["start", "stop"], "description": "start or stop." }
                }),
                &["display_id", "action"],
            ),
            PLAIN,
        ),
    ]
}
