//! Tools that read and act on a window's elements.

use super::parameters::{
    at_step_end_schema, display_id, element_match, expect_seconds_schema, in_seconds_schema,
    max_depth, object, purpose_schema, tree_root, turn, window_id,
};
use super::{PLAIN, READ_ONLY, tool};
use serde_json::{Value, json};

pub(super) fn tools() -> Vec<Value> {
    vec![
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
