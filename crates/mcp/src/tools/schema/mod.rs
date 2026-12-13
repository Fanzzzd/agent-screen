//! Schemas are written out as JSON so the model reads exactly what is here.

mod parameters;

use self::parameters::{
    at_step_end_schema, coordinate, display_id, element_match, expect_seconds_schema,
    in_seconds_schema, max_depth, object, purpose_schema, timeout, tree_root, turn,
    user_instruction, window_id,
};
use serde_json::{Value, json};

struct Hints {
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    /// Reaches beyond the Mac: a URL in a browser, or GitHub.
    open_world: bool,
}

const PLAIN: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
    open_world: false,
};
const READ_ONLY: Hints = Hints {
    read_only: true,
    ..PLAIN
};
const OPEN_WORLD: Hints = Hints {
    open_world: true,
    ..PLAIN
};

/// Whether tool `name` only reads, so a call cut off midway is safe to
/// repeat.
pub fn read_only(name: &str) -> bool {
    definitions()
        .iter()
        .find(|t| t["name"] == name)
        .is_some_and(|t| t["annotations"]["readOnlyHint"] == true)
}

fn tool(name: &str, title: &str, description: &[&str], input: Value, hints: Hints) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description.join(" "),
        "inputSchema": input,
        "annotations": {
            "title": title,
            "readOnlyHint": hints.read_only,
            "destructiveHint": hints.destructive,
            "idempotentHint": hints.idempotent,
            "openWorldHint": hints.open_world
        }
    })
}

/// Claude Code defers MCP tools behind its tool search and shows only their
/// names. A tool marked here loads upfront, so the model sees what it is for
/// before it reaches for open -a or AppleScript.
fn always_load(mut tool: Value) -> Value {
    tool["_meta"] = json!({ "anthropic/alwaysLoad": true });
    tool
}

pub fn definitions() -> Vec<Value> {
    vec![
        tool(
            "get_diagnostics",
            "Collect bug report diagnostics",
            &[
                "Collect build metadata for THIS MCP process and the responding Agent Screen app, for a bug report a person files by hand.",
                "To report an Agent Screen bug yourself, call report_issue, which includes this report.",
                "Works before create_display. Starts nothing, changes nothing and uploads nothing.",
            ],
            object(json!({}), &[]),
            READ_ONLY,
        ),
        tool(
            "report_issue",
            "Report an Agent Screen bug",
            &[
                "Report a bug in Agent Screen itself: one of its tools failed, hung or did something other than its description says.",
                "Not for bugs in the app you operate, and not for your own mistakes. Call it once per failure, in the session where it happened.",
                "Agent Screen adds its versions, your client's name, this session's diagnostics and its log lines.",
                "Reports are public. Known private patterns are redacted, but not every private word can be:",
                "write only about Agent Screen's behavior, never what the user typed or what a window showed.",
                "The report waits on a card under Agent Screen's menu bar icon until the user reviews and submits it; nothing leaves the Mac before.",
                "The result shows the report as it would be sent and a status: waiting_for_user, duplicate (with the known issue's number),",
                "fixed_in_newer_release (ask the user to update), already_reported, too_many or off. Tell the user what happened.",
            ],
            object(
                json!({
                    "title": { "type": "string", "description": "One line naming the failure, such as \"computer left_click on a Safari tab does nothing\"." },
                    "steps": {
                        "type": "array",
                        "description": "What you did, in order, as sentences about Agent Screen's tools.",
                        "items": { "type": "string" }
                    },
                    "calls": {
                        "type": "array",
                        "description": "The Agent Screen tool calls that led to the failure, in order. Arguments keep only handles, coordinates, actions and sizes; text, titles, URLs and paths are removed.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tool": { "type": "string" },
                                "arguments": { "type": "object" },
                                "result": { "type": "string", "description": "What the call returned, shortened." }
                            },
                            "required": ["tool"]
                        }
                    },
                    "expected": { "type": "string", "description": "What you expected to happen." },
                    "actual": { "type": "string", "description": "What happened instead." },
                    "reproducible": { "type": "string", "enum": ["always", "sometimes", "once", "unknown"], "description": "Whether doing it again fails again. Default unknown." },
                    "tool": { "type": "string", "description": "The Agent Screen tool that failed, such as computer." },
                    "error": { "type": "string", "description": "The error text that tool returned, exactly. Reports with the same tool and error count as the same failure." }
                }),
                &["title", "expected", "actual"],
            ),
            OPEN_WORLD,
        ),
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
        tool(
            "computer",
            "Operate the display",
            &[
                "See and operate your Agent Display. Coordinates are screenshot pixels from the display's top-left corner.",
                "Each action returns a fresh screenshot, unless screenshot is false; wait and cursor_position return text only,",
                "and zoom returns a region at up to twice the detail, to read small text (aim with the full screenshot).",
                "type sends about 200 characters a second: for long text in a field, use act_on_element insert_text.",
                "Keys go to the window you last clicked; after a shortcut opens a window, click in it before typing.",
                "Apps here stay in the background, so shortcuts that act on the selection (copy, paste, undo, bold) do nothing;",
                "use act_on_element read_text, insert_text or set_value. App commands such as cmd+n, and cmd+a, work.",
                "The strip at the top takes no clicks: reach an app's menus through the menu bar list at the end of get_window_state.",
                "When the app is also the user's front app, with another of its windows focused, a single left click and type",
                "go in through accessibility. Other input waits up to 30 s for that window to lose focus, then returns",
                "input_pending with a request_id: repeat the action or call input_queue wait. It still runs by itself once the",
                "user leaves, or at once if they press Let the agent continue, unless another action of yours replaces it.",
                "The text says how input went in.",
                "On a phone: left_click taps, double_click double-taps, right_click long-presses, left_click_drag swipes, scroll",
                "swipes the content, and key takes one phone key: home, back, recents, power, lock, volume_up, volume_down, mute, enter or backspace.",
                "For a drag left_click_drag can't express, use left_mouse_down, mouse_move steps, then left_mouse_up;",
                "without a coordinate they act at the pointer.",
                "A drag that needs the user's pointer, such as one between windows, returns input_pending: nothing was sent; see input_queue.",
                "Click with the normal background route first. If the screenshot shows a click had no effect, retry the same left,",
                "double or triple click with real_input true, which asks the user to allow their real pointer. Never on the first try.",
                "Some apps show their own pop-ups, as a profile card or a more menu, only while in front: the text then says a pop-up",
                "closed at once. Open it with real_input true. In Auto and YOLO its app then stays in front until your next input on",
                "the display has run, 20 s at most: choose in the pop-up in your next call. A click aimed at a pop-up that closed",
                "since your last screenshot is refused and sends nothing.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "action": { "type": "string", "enum": [
                        "screenshot", "left_click", "right_click", "middle_click", "double_click", "triple_click",
                        "mouse_move", "left_click_drag", "left_mouse_down", "left_mouse_up", "scroll", "type", "key",
                        "hold_key", "cursor_position", "zoom", "wait"
                    ] },
                    "coordinate": coordinate(),
                    "start_coordinate": coordinate(),
                    "region": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 4,
                        "maxItems": 4,
                        "description": "[x0, y0, x1, y1] in screenshot pixels, for zoom."
                    },
                    "text": { "type": "string", "description": "type: the text. key: an xdotool chord such as \"Return\", \"cmd+l\" or \"cmd+shift+t\"; hold_key: the key to hold. Clicks, drags and scroll: held modifiers such as \"shift\" or \"cmd+shift\"." },
                    "scroll_direction": { "type": "string", "enum": ["up", "down", "left", "right"], "description": "up, down, left or right. Default down." },
                    "scroll_amount": { "type": "integer", "description": "Scroll wheel clicks. Default 3." },
                    "duration": { "type": "number", "description": "Seconds: for wait, at most 30; for hold_key, at most 10." },
                    "screenshot": { "type": "boolean", "description": "false returns only the action's text, without the screenshot, for steps you don't need to see, such as a run of key presses. Default true." },
                    "real_input": {
                        "type": "boolean",
                        "description": "For left_click, double_click, triple_click, left_click_drag or left_mouse_down, after a background attempt visibly had no effect: ask the user to allow their real pointer. It runs only once they allow it, or as their Autonomy Mode permits."
                    },
                    "via_input_method": {
                        "type": "boolean",
                        "description": "For type and key: send the keys through the user's input method (pinyin, Japanese, Korean) so they compose; text is then the keys to press, such as \"nihao \" for 你好. Compose and commit in one call, at most 250 keys. It briefly brings the app to the front and uses the user's keyboard: only to test input-method behavior."
                    },
                    "input_source": {
                        "type": "string",
                        "description": "With via_input_method: the input source for the call, such as com.apple.inputmethod.SCIM.ITABC. Default: the current one."
                    },
                    "turn": turn("every window on the display"),
                    "purpose": purpose_schema(),
                    "expect_seconds": expect_seconds_schema(),
                    "in_seconds": in_seconds_schema(),
                    "at_step_end": at_step_end_schema()
                }),
                &["display_id", "action"],
            ),
            PLAIN,
        ),
        tool(
            "input_queue",
            "Inspect or withdraw an input request",
            &[
                "A drag or click that needs the user's pointer enters the shared Input Queue and reports its request_id.",
                "wait waits for approval and then for the drag or click to finish; status lists your requests and the shared queue summary;",
                "withdraw cancels one; defer with request_id and after moves your queued request behind a peer label from queue;",
                "done withdraws and clears this session's requests on all its displays, once you need no more input.",
                "request asks for approval ahead, with a reason and a stable operation token (repeating the token returns its newest request),",
                "but runs nothing: once approved, send the complete drag or click with real_input.",
                "approved means allowed, not run: only completed means it ran. approval_lapsed means the approval ended with nothing run,",
                "and the user won't be asked again. waiting_for_app is a click, key or type that only the user's focused window",
                "of its app blocks: it needs no approval, runs once that window loses focus or the user presses Let the agent continue,",
                "for up to 10 minutes, and wait returns its result.",
                "After input_pending, don't continue a split drag or assume success;",
                "use a background alternative or request_help.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "action": { "type": "string", "enum": ["request", "wait", "status", "withdraw", "defer", "done"] },
                    "request_id": { "type": "integer", "minimum": 1, "description": "The request_id reported by the blocked action or input_queue." },
                    "operation": { "type": "string", "minLength": 1, "maxLength": 2048, "description": "For request: a stable token for this intended action. Reuse it when retrying the same request." },
                    "reason": { "type": "string", "minLength": 1, "maxLength": 300, "description": "For request: what the user is being asked to approve." },
                    "after": { "type": "string", "minLength": 1, "maxLength": 80, "description": "For defer: peer label from queue to move this request behind." },
                    "purpose": purpose_schema(),
                    "expect_seconds": expect_seconds_schema(),
                    "timeout_seconds": { "type": "number", "minimum": 0, "maximum": 60, "description": "For request or wait: seconds to wait. Default 60. Timeout keeps the request queued." },
                }),
                &["display_id", "action"],
            ),
            PLAIN,
        ),
        tool(
            "wait_for_control",
            "Wait for the user to hand the display back",
            &[
                "Block until the user stops operating your display (a Takeover) and hands it back, or until the timeout.",
                "Call it after any tool fails with a takeover error. Returns at once if you already have control.",
                "When the user collapses the Viewer, Agent Screen asks them at once whether you may continue; their answer",
                "returns here. When they collapse it or stop touching the display, it also returns state: user_may_be_done",
                "with a screenshot: check your step, then call request_control with resume if it is done, or wait again.",
            ],
            object(
                json!({ "display_id": display_id(), "timeout_seconds": timeout() }),
                &["display_id"],
            ),
            READ_ONLY,
        ),
        tool(
            "request_help",
            "Ask the user to step in",
            &[
                "Ask the user to step in on your display for something you cannot do, such as a login, a two-factor code,",
                "or a captcha they prefer to do. They get a card and a notification with your reason, and the call waits",
                "for their answer: tookOver (they took over and handed the display back), continue (go on without them),",
                "handedOver (one of their windows, named in window), or instructions (user_reply holds their words: follow",
                "them for this step). Take a screenshot before you go on. On a timeout the request stays open; call",
                "wait_for_control to keep waiting. If you got past it yourself, call it with withdraw: true. When the user",
                "answers in this chat instead (\"done, go on\"), pass their words as user_instruction to close the request;",
                "use it only for an explicit answer the user gave in this chat. After a Takeover it can return",
                "state: user_may_be_done; see request_control's resume.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "reason": { "type": "string", "description": "What you need the user to do, in one short sentence." },
                    "steps": { "type": "array", "items": { "type": "string" }, "maxItems": 5, "description": "Up to 5 short steps, when the reason alone can't say how. The Viewer lists them while the user is in control." },
                    "withdraw": { "type": "boolean", "description": "Take back the open request instead; reason is then not needed." },
                    "user_instruction": user_instruction("go on without them stepping in"),
                    "timeout_seconds": timeout()
                }),
                &["display_id"],
            ),
            PLAIN,
        ),
        tool(
            "request_control",
            "Ask the user to hand the display back",
            &[
                "While the user is operating your display (a Takeover) and you need it to go on, ask them to hand it",
                "back, with a short reason. They get a card with Let <agent> Continue and Keep Control, and the call",
                "waits like wait_for_control. control: user with kept: true means they chose to keep control: don't ask",
                "again right away. One request per display: asking again while one is open waits on. On a timeout the request stays open;",
                "call wait_for_control, or withdraw: true when you no longer need the display.",
                "When the user tells you in this chat to continue (\"go ahead\"), pass their words as user_instruction:",
                "the Takeover ends at once. When they tell you to stop and let them take over, pass their words with",
                "control: user. Use user_instruction only for an explicit instruction from the user, never on your own judgment.",
                "After a wait returns state: user_may_be_done, and only once you see your step done on screen, pass resume",
                "with what you saw and that reply's signal_id: the Takeover ends, and the user sees a notice with Take Over. It is refused while the",
                "user is still touching the display, after they chose Keep Control, and with no sign they are done; a refusal asks them nothing.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "reason": { "type": "string", "description": "Why you need the display back, in one short sentence." },
                    "withdraw": { "type": "boolean", "description": "Take back the open request instead; reason is then not needed." },
                    "resume": { "type": "string", "description": "After state: user_may_be_done, what you saw that shows your step is done, in one short sentence. Ends the Takeover; reason is then not needed." },
                    "signal_id": { "type": "integer", "description": "With resume: the signal_id from the user_may_be_done reply." },
                    "user_instruction": user_instruction("continue, or to stop and let them take over"),
                    "control": { "type": "string", "enum": ["agent", "user"], "description": "With user_instruction: agent (default) hands the display back to you; user starts a Takeover." },
                    "timeout_seconds": timeout()
                }),
                &["display_id"],
            ),
            PLAIN,
        ),
        tool(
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
            object(
                json!({
                    "display_id": display_id(),
                    "action": { "type": "string", "enum": ["grant", "revoke", "return", "status"] },
                    "apps": { "type": "array", "items": { "type": "string" }, "description": "For grant and revoke: app names or bundle ids, e.g. \"Safari\" or \"com.utmapp.UTM\"." },
                    "all": { "type": "boolean", "description": "For grant: every app. For return: every Handover. revoke without apps takes back the whole grant." },
                    "window_id": { "type": "integer", "description": "For return: the Handover to give back." },
                    "user_instruction": user_instruction("do this; required for grant and return")
                }),
                &["display_id", "action"],
            ),
            PLAIN,
        ),
        tool(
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
            object(
                json!({
                    "display_id": display_id(),
                    "strays": { "type": "boolean", "description": "List your apps' windows that opened off the display, and your windows that left it." }
                }),
                &["display_id"],
            ),
            READ_ONLY,
        ),
        tool(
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
            object(
                json!({
                    "display_id": display_id(),
                    "window_id": { "type": "integer", "description": "The window to move: a stray, the user's (on their screen or on a display no session uses), one on another of your displays, another session's (it moves by turn), or one already here." },
                    "app": { "type": "string", "description": "Instead of window_id: the app whose front window to move, by name or bundle id, e.g. \"UTM\" or \"com.utmapp.UTM\"." },
                    "x": { "type": "number", "description": "Left edge in screenshot pixels from the display's left edge." },
                    "y": { "type": "number", "description": "Top edge in screenshot pixels from the display's top edge." },
                    "width": { "type": "number", "description": "Width in screenshot pixels." },
                    "height": { "type": "number", "description": "Height in screenshot pixels." },
                    "timeout_seconds": { "type": "number", "minimum": 1, "maximum": 600, "description": "How long to wait for the user to answer a request for one of their windows, or for another session's window, 1 to 600. Default 120." },
                    "user_instruction": user_instruction("take this window"),
                    "turn": turn("this window"),
                    "purpose": purpose_schema(),
                    "expect_seconds": expect_seconds_schema(),
                    "in_seconds": in_seconds_schema(),
                    "at_step_end": at_step_end_schema()
                }),
                &["display_id"],
            ),
            PLAIN,
        ),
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
        tool(
            "get_window_state",
            "See one window",
            &[
                "Screenshot of one window on your display plus its accessibility tree. Every element has a number in",
                "brackets that act_on_element takes, and its center in screenshot pixels. A number stays with its element;",
                "one whose element went away fails instead of hitting another. In a large window, read first with a small",
                "max_depth (a branch with unread children is marked \"more inside\"), then read that branch with root.",
                "On a phone, window 1 is its screen, and the tree comes from Android UI Automator or WebDriverAgent.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "window_id": window_id(),
                    "root": tree_root(),
                    "max_depth": max_depth(),
                    "image": { "type": "boolean", "description": "false leaves out the window image and returns the tree only. Default true." },
                    "turn": turn("this window"),
                    "purpose": purpose_schema(),
                    "in_seconds": in_seconds_schema(),
                    "at_step_end": at_step_end_schema()
                }),
                &["display_id", "window_id"],
            ),
            READ_ONLY,
        ),
        tool(
            "act_on_element",
            "Act on a window element",
            &[
                "Act on an element from get_window_state, then return the window's new state. press, show_menu, focus,",
                "set_value, increment, decrement and scroll_into_view use accessibility actions, which reach the app without",
                "focusing it; click, double_click and right_click post a click at the element's center, in the background.",
                "press falls back to that click when the element has no press action; increment and decrement never do.",
                "Pressing a menubaritem lists that menu's items instead of opening it.",
                "set_value replaces a field's text. On a popupbutton or a web page's select it takes the exact full title of",
                "an item, case included, and never opens the menu: prefer it to opening a menu, which closes at the user's",
                "next key anywhere. read_text returns a text element's whole value and selection, which the tree cuts at",
                "80 characters: use it to copy. insert_text replaces the selection, or inserts at the caret: use it to paste.",
                "If an action is not confirmed, check the current value before retrying.",
                "result picks what comes back: state (default), the whole window state; changes, only the elements that",
                "appeared (+), changed (~) or went away (-) since the last read with the same root and max_depth, with the",
                "window image; none, only that it is done. root and max_depth scope the returned state, not the target.",
                "On a phone: press, click and focus tap; double_click double-taps; right_click and show_menu long-press;",
                "set_value and insert_text tap the element and type; read_text reads it.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "window_id": window_id(),
                    "element": { "type": "integer", "description": "The bracketed number from get_window_state." },
                    "action": { "type": "string", "enum": [
                        "press", "click", "double_click", "right_click", "show_menu", "focus", "set_value", "insert_text",
                        "read_text", "scroll_into_view", "increment", "decrement"
                    ] },
                    "value": { "type": "string", "description": "Text for set_value and insert_text." },
                    "real_input": {
                        "type": "boolean",
                        "description": "Only for press on an Electron app's menu bar item. true: a real click once the user allows it. false: the item's keyboard shortcut, which some apps ignore while a text field has focus. Default: a real click only while a text field has focus."
                    },
                    "result": { "type": "string", "enum": ["state", "changes", "none"], "description": "What to return after the action. Default state." },
                    "root": tree_root(),
                    "max_depth": max_depth(),
                    "turn": turn("this window"),
                    "purpose": purpose_schema(),
                    "expect_seconds": expect_seconds_schema(),
                    "in_seconds": in_seconds_schema(),
                    "at_step_end": at_step_end_schema()
                }),
                &["display_id", "window_id", "element", "action"],
            ),
            PLAIN,
        ),
        tool(
            "wait_for_change",
            "Wait for a window to change",
            &[
                "Wait until one window on your display changes, then say what changed, instead of sleeping and taking",
                "screenshots: use it after an action whose effect lands later, such as a sent message or a page load.",
                "It compares the window's tree with the last tree you got for it with the same root and max_depth (from",
                "get_window_state, act_on_element or an earlier wait), so a change that landed before the call fires at once.",
                "It fires on changed (any element appearing, changing or going away), or on appears or disappears: more or",
                "fewer elements matching role and text than that tree had. It returns the conditions that fired and the",
                "changes (+ new, ~ changed, - gone), or timed_out; also when the window closes, leaves your display or goes out",
                "of sight (minimized, its app hidden, or on another macOS Space), or the display ends. timeout_seconds is 30 by default and at most 120: call again to keep waiting. A read sees at most",
                "400 elements: in a long window, such as a chat",
                "history, pass root to watch the part you need.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "window_id": window_id(),
                    "root": tree_root(),
                    "max_depth": max_depth(),
                    "changed": {
                        "type": "boolean",
                        "description": "Fire on any element appearing, changing or going away. Default: true unless appears or disappears is given."
                    },
                    "appears": element_match("Fire when more elements match than that tree had, such as a new row."),
                    "disappears": element_match("Fire when fewer elements match than that tree had, such as a spinner gone."),
                    "timeout_seconds": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 120,
                        "description": "Seconds to wait, at most 120. Default 30; 0 checks once."
                    },
                    "turn": turn("this window"),
                    "purpose": purpose_schema(),
                    "in_seconds": in_seconds_schema(),
                    "at_step_end": at_step_end_schema()
                }),
                &["display_id", "window_id"],
            ),
            READ_ONLY,
        ),
    ]
}
