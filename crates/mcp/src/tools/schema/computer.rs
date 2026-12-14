//! The computer tool: input to a whole display.

use super::parameters::{
    at_step_end_schema, coordinate, display_id, expect_seconds_schema, in_seconds_schema, object,
    purpose_schema, turn,
};
use super::{PLAIN, tool};
use serde_json::{Value, json};

pub(super) fn tools() -> Vec<Value> {
    vec![tool(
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
    )]
}
