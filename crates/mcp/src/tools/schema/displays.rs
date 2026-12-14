//! Tools that create, attach to, end and record displays.

use super::parameters::{DisplayIdParam, ExpectSecondsParam, PurposeParam};
use super::{Hints, PLAIN, always_load, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct CreateDisplayParams {
    #[schemars(
        description = "Short task title shown to the user, e.g. \"Book flights\". Give each of the session's displays its own."
    )]
    title: Option<String>,
    #[schemars(
        description = "Make another display instead of returning the latest. Each one makes the whole Mac reconfigure its screens: only when the task needs two at once. At most 4 per session."
    )]
    new: Option<bool>,
    #[schemars(
        description = "Width in points, 640 to 2560. Default 1280. A wider display's screenshots are scaled down to fit the image limit.",
        range(min = 640, max = 2560)
    )]
    width: Option<i64>,
    #[schemars(
        description = "Height in points, 480 to 1600. Default 800.",
        range(min = 480, max = 1600)
    )]
    height: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct UseDisplayParams {
    #[schemars(
        description = "\"main\" (default) or part of a physical display's name, such as \"Studio Display\" or \"Built-in\". Omit if passing screen_id."
    )]
    screen: Option<String>,
    #[schemars(
        description = "Exact physical screen_id from a previous use_display reply's screens list. Omit if passing screen."
    )]
    screen_id: Option<i64>,
    #[schemars(
        description = "Attach to a connected phone: \"any\" when one is connected, its phone_id or part of its name from phones, or a platform (android, ios_usb, iphone_mirroring, ios_simulator). Not with screen or screen_id."
    )]
    phone: Option<String>,
    #[schemars(
        description = "The user's own words from this chat that tell you to operate this phone, quoted exactly. Agent Screen can't see the chat; it shows and records them."
    )]
    user_instruction: Option<String>,
    #[schemars(description = "With phone: a short reason the user sees if they are asked.")]
    reason: Option<String>,
    #[schemars(
        description = "With phone: seconds to wait for the user's answer if they are asked. Default 60.",
        range(min = 5.0, max = 300.0)
    )]
    timeout_seconds: Option<f64>,
    #[schemars(description = "Short task title shown to the user while attached.")]
    title: Option<String>,
    purpose: Option<PurposeParam>,
    expect_seconds: Option<ExpectSecondsParam>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct EndDisplayParams {
    display_id: DisplayIdParam,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RecordActionParam {
    Start,
    Stop,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct RecordDisplayParams {
    display_id: DisplayIdParam,
    #[schemars(description = "start or stop.")]
    action: RecordActionParam,
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        always_load(tool::<CreateDisplayParams>(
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
            PLAIN,
        )),
        tool::<UseDisplayParams>(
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
            PLAIN,
        ),
        tool::<EndDisplayParams>(
            "end_display",
            "End Agent Display",
            &[
                "Finish with the display. It accepts no more input and its display_id stops working.",
                "On a virtual Agent Display, windows the user handed over go back to them, remaining windows wait for review (give each a set_disposition first), and an empty display closes.",
                "On a physical User Display, it detaches without closing or moving any window. On a phone, it detaches and closes nothing.",
                "Your other displays, if any, go on.",
            ],
            Hints {
                destructive: true,
                ..PLAIN
            },
        ),
        tool::<RecordDisplayParams>(
            "record_display",
            "Record the display to video",
            &[
                "start records the display to an MP4 in ~/Movies/Agent Screen, with a timeline beside it: one JSON line per",
                "action you take and per Takeover, each with t, its seconds into the video. stop finishes both and returns",
                "their paths, and under sound which apps are heard: only an app whose every window is on your display.",
                "A recording also stops when the display ends, and after 30 minutes. The user sees that the display is being recorded.",
            ],
            PLAIN,
        ),
    ]
}
