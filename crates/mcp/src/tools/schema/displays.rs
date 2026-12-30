//! Tools that create, attach to, end and record displays.

use super::super::args::opt_whole_i64;
use super::parameters::{DisplayIdParam, ExpectSecondsParam, PurposeParam};
use super::{Hints, PLAIN, always_load, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Default, Deserialize, JsonSchema)]
pub(crate) struct CreateDisplayParams {
    /// Short task title shown to the user, e.g. "Book flights". Give each of the session's displays its own.
    pub(crate) title: Option<String>,
    /// Make another display instead of returning the latest. Each one makes the whole Mac reconfigure its screens: only when the task needs two at once. At most 4 per session.
    pub(crate) new: Option<bool>,
    /// Width in points, 640 to 2560. Default 1280. A wider display's screenshots are scaled down to fit the image limit.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    #[schemars(range(min = 640, max = 2560))]
    pub(crate) width: Option<i64>,
    /// Height in points, 480 to 1600. Default 800.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    #[schemars(range(min = 480, max = 1600))]
    pub(crate) height: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct UseDisplayParams {
    /// "main" (default) or part of a physical display's name, such as "Studio Display" or "Built-in". Omit if passing screen_id.
    pub(crate) screen: Option<String>,
    /// Exact physical screen_id from a previous use_display reply's screens list. Omit if passing screen.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) screen_id: Option<i64>,
    /// Attach to a connected phone: "any" when one is connected, its phone_id or part of its name from phones, or a platform (android, ios_usb, iphone_mirroring, ios_simulator). Not with screen or screen_id.
    pub(crate) phone: Option<String>,
    /// The user's own words from this chat that tell you to operate this phone, quoted exactly. Agent Screen can't see the chat; it shows and records them.
    pub(crate) user_instruction: Option<String>,
    /// With phone: a short reason the user sees if they are asked.
    pub(crate) reason: Option<String>,
    /// With phone: seconds to wait for the user's answer if they are asked. Default 60.
    #[schemars(range(min = 5.0, max = 300.0))]
    pub(crate) timeout_seconds: Option<f64>,
    /// Short task title shown to the user while attached.
    pub(crate) title: Option<String>,
    pub(crate) purpose: Option<PurposeParam>,
    pub(crate) expect_seconds: Option<ExpectSecondsParam>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct EndDisplayParams {
    pub(crate) display_id: DisplayIdParam,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecordActionParam {
    Start,
    Stop,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct RecordDisplayParams {
    pub(crate) display_id: DisplayIdParam,
    /// start or stop.
    pub(crate) action: RecordActionParam,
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
                "To open an app at the default size, skip this call: launch_app without display_id makes the display and returns a screenshot.",
                "Put windows on it with launch_app or place_window, then operate it with computer.",
                "When a result takes time, call wait_for_change instead of a fixed wait.",
                "When one of these tools fails with an internal error, call report_issue, even when another way then works.",
                "Pass finish on the computer action you expect to be the last. If your last step was something else, call set_disposition with keep or close for each window you opened, then end_display, before your last message.",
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
                "(iOS 27 or later), iPhone Mirroring or a booted iOS Simulator. The reply has display_kind phone, a screenshot, and phones,",
                "every phone the user added. Asking for one they haven't added shows them a card to add it. Use computer with screenshot coordinates on iOS. computer, request_help, request_control,",
                "wait_for_control and end_display work on it. Ask the user to operate a phone first, or quote their words in",
                "user_instruction. Pass \"any\" when one phone is connected; otherwise pick a phone_id or platform.",
            ],
            PLAIN,
        ),
        tool::<EndDisplayParams>(
            "end_display",
            "End Agent Display",
            &[
                "Close the Agent Display when you are done, or detach from a User Display or phone without closing its windows.",
                "For a virtual display, windows stay on the Mac for the user to review until they dismiss it.",
                "Call it when you finish so the user can review and dismiss the display.",
            ],
            Hints {
                destructive: true,
                ..PLAIN
            },
        ),
        tool::<RecordDisplayParams>(
            "record_display",
            "Record the display to a video",
            &[
                "Start or stop recording an Agent Display to an MP4 file on disk. The recording runs in the app until",
                "you stop it, or until the display ends, when the path is returned or saved under ~/Library/Application",
                "Support/Agent Screen/Recordings. Use it when the user asks to record a task or wants a video of what you",
                "did, or when a bug needs a video to reproduce.",
            ],
            PLAIN,
        ),
    ]
}
