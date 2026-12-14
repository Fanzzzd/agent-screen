//! Tools that read and act on a window's elements.

use super::parameters::{
    AtStepEndParam, DisplayIdParam, ElementMatchParam, ExpectSecondsParam, InSecondsParam,
    MaxDepthParam, PurposeParam, TreeRootParam, TurnParam, WindowIdParam,
};
use super::{PLAIN, READ_ONLY, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct GetWindowStateParams {
    display_id: DisplayIdParam,
    window_id: WindowIdParam,
    root: Option<TreeRootParam>,
    max_depth: Option<MaxDepthParam>,
    #[schemars(
        description = "false leaves out the window image and returns the tree only. Default true."
    )]
    image: Option<bool>,
    #[schemars(
        description = "Your state for this window once the call ends: use, free or done. See set_disposition."
    )]
    turn: Option<TurnParam>,
    purpose: Option<PurposeParam>,
    in_seconds: Option<InSecondsParam>,
    at_step_end: Option<AtStepEndParam>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ElementActionParam {
    Press,
    Click,
    DoubleClick,
    RightClick,
    ShowMenu,
    Focus,
    SetValue,
    InsertText,
    ReadText,
    ScrollIntoView,
    Increment,
    Decrement,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ElementResultParam {
    State,
    Changes,
    None,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct ActOnElementParams {
    display_id: DisplayIdParam,
    window_id: WindowIdParam,
    #[schemars(description = "The bracketed number from get_window_state.")]
    element: i64,
    action: ElementActionParam,
    #[schemars(description = "Text for set_value and insert_text.")]
    value: Option<String>,
    #[schemars(
        description = "Only for press on an Electron app's menu bar item. true: a real click once the user allows it. false: the item's keyboard shortcut, which some apps ignore while a text field has focus. Default: a real click only while a text field has focus."
    )]
    real_input: Option<bool>,
    #[schemars(description = "What to return after the action. Default state.")]
    result: Option<ElementResultParam>,
    root: Option<TreeRootParam>,
    max_depth: Option<MaxDepthParam>,
    #[schemars(
        description = "Your state for this window once the call ends: use, free or done. See set_disposition."
    )]
    turn: Option<TurnParam>,
    purpose: Option<PurposeParam>,
    expect_seconds: Option<ExpectSecondsParam>,
    in_seconds: Option<InSecondsParam>,
    at_step_end: Option<AtStepEndParam>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct WaitForChangeParams {
    display_id: DisplayIdParam,
    window_id: WindowIdParam,
    root: Option<TreeRootParam>,
    max_depth: Option<MaxDepthParam>,
    #[schemars(
        description = "Fire on any element appearing, changing or going away. Default: true unless appears or disappears is given."
    )]
    changed: Option<bool>,
    #[schemars(
        description = "Fire when more elements match than that tree had, such as a new row. Give role, text or both."
    )]
    appears: Option<ElementMatchParam>,
    #[schemars(
        description = "Fire when fewer elements match than that tree had, such as a spinner gone. Give role, text or both."
    )]
    disappears: Option<ElementMatchParam>,
    #[schemars(
        description = "Seconds to wait, at most 120. Default 30; 0 checks once.",
        range(min = 0.0, max = 120.0)
    )]
    timeout_seconds: Option<f64>,
    #[schemars(
        description = "Your state for this window once the call ends: use, free or done. See set_disposition."
    )]
    turn: Option<TurnParam>,
    purpose: Option<PurposeParam>,
    in_seconds: Option<InSecondsParam>,
    at_step_end: Option<AtStepEndParam>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool::<GetWindowStateParams>(
            "get_window_state",
            "See one window",
            &[
                "Screenshot of one window on your display plus its accessibility tree. Every element has a number in",
                "brackets that act_on_element takes, and its center in screenshot pixels. A number stays with its element;",
                "one whose element went away fails instead of hitting another. In a large window, read first with a small",
                "max_depth (a branch with unread children is marked \"more inside\"), then read that branch with root.",
                "On a phone, window 1 is its screen, and the tree comes from Android UI Automator or WebDriverAgent.",
            ],
            READ_ONLY,
        ),
        tool::<ActOnElementParams>(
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
            PLAIN,
        ),
        tool::<WaitForChangeParams>(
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
            READ_ONLY,
        ),
    ]
}
