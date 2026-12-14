//! The computer tool: input to a whole display.

use super::parameters::{
    AtStepEndParam, Coordinate, DisplayIdParam, ExpectSecondsParam, InSecondsParam, PurposeParam,
    Region, TurnParam,
};
use super::{PLAIN, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ComputerActionParam {
    Screenshot,
    LeftClick,
    RightClick,
    MiddleClick,
    DoubleClick,
    TripleClick,
    MouseMove,
    LeftClickDrag,
    LeftMouseDown,
    LeftMouseUp,
    Scroll,
    Type,
    Key,
    HoldKey,
    CursorPosition,
    Zoom,
    Wait,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ScrollDirectionParam {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct ComputerParams {
    display_id: DisplayIdParam,
    action: ComputerActionParam,
    coordinate: Option<Coordinate>,
    start_coordinate: Option<Coordinate>,
    region: Option<Region>,
    #[schemars(
        description = "type: the text. key: an xdotool chord such as \"Return\", \"cmd+l\" or \"cmd+shift+t\"; hold_key: the key to hold. Clicks, drags and scroll: held modifiers such as \"shift\" or \"cmd+shift\"."
    )]
    text: Option<String>,
    #[schemars(description = "up, down, left or right. Default down.")]
    scroll_direction: Option<ScrollDirectionParam>,
    #[schemars(description = "Scroll wheel clicks. Default 3.")]
    scroll_amount: Option<i64>,
    #[schemars(description = "Seconds: for wait, at most 30; for hold_key, at most 10.")]
    duration: Option<f64>,
    #[schemars(
        description = "false returns only the action's text, without the screenshot, for steps you don't need to see, such as a run of key presses. Default true."
    )]
    screenshot: Option<bool>,
    #[schemars(
        description = "For left_click, double_click, triple_click, left_click_drag or left_mouse_down, after a background attempt visibly had no effect: ask the user to allow their real pointer. It runs only once they allow it, or as their Autonomy Mode permits."
    )]
    real_input: Option<bool>,
    #[schemars(
        description = "For type and key: send the keys through the user's input method (pinyin, Japanese, Korean) so they compose; text is then the keys to press, such as \"nihao \" for 你好. Compose and commit in one call, at most 250 keys. It briefly brings the app to the front and uses the user's keyboard: only to test input-method behavior."
    )]
    via_input_method: Option<bool>,
    #[schemars(
        description = "With via_input_method: the input source for the call, such as com.apple.inputmethod.SCIM.ITABC. Default: the current one."
    )]
    input_source: Option<String>,
    #[schemars(
        description = "Your state for every window on the display once the call ends: use, free or done. See set_disposition."
    )]
    turn: Option<TurnParam>,
    purpose: Option<PurposeParam>,
    expect_seconds: Option<ExpectSecondsParam>,
    in_seconds: Option<InSecondsParam>,
    at_step_end: Option<AtStepEndParam>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![tool::<ComputerParams>(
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
        PLAIN,
    )]
}
