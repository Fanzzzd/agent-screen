//! Tools that read and act on a window's elements.

use super::super::args::whole_i64;
use super::parameters::{
    AtStepEndParam, DisplayIdParam, ElementMatchParam, ExpectSecondsParam, InSecondsParam,
    MaxDepthParam, PurposeParam, TreeRootParam, TurnParam, WindowIdParam,
};
use super::{PLAIN, READ_ONLY, tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
pub(crate) struct GetWindowStateParams {
    pub(crate) display_id: DisplayIdParam,
    pub(crate) window_id: WindowIdParam,
    pub(crate) root: Option<TreeRootParam>,
    pub(crate) max_depth: Option<MaxDepthParam>,
    /// false leaves out the window image and returns the tree only. Default true.
    pub(crate) image: Option<bool>,
    pub(crate) turn: Option<TurnParam>,
    pub(crate) purpose: Option<PurposeParam>,
    pub(crate) in_seconds: Option<InSecondsParam>,
    pub(crate) at_step_end: Option<AtStepEndParam>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::AsRefStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ElementActionParam {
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

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ElementResultParam {
    State,
    Changes,
    None,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ActOnElementParams {
    pub(crate) display_id: DisplayIdParam,
    pub(crate) window_id: WindowIdParam,
    /// The bracketed number from get_window_state.
    #[serde(deserialize_with = "whole_i64")]
    pub(crate) element: i64,
    pub(crate) action: ElementActionParam,
    /// Text for set_value and insert_text.
    pub(crate) value: Option<String>,
    /// For right_click on an Agent Display, true retries a failed background click with the real pointer in Auto or YOLO. For press on an Electron menu bar item, true requests a real click, false uses its shortcut. By default press requests a real click only while a text field has focus.
    pub(crate) real_input: Option<bool>,
    /// Default: changes with an image, or the current tree when a diff would lose context.
    pub(crate) result: Option<ElementResultParam>,
    /// Override the image independently. With result none, true returns a display screenshot without reading the tree.
    pub(crate) image: Option<bool>,
    pub(crate) root: Option<TreeRootParam>,
    pub(crate) max_depth: Option<MaxDepthParam>,
    pub(crate) expect_seconds: Option<ExpectSecondsParam>,
    pub(crate) turn: Option<TurnParam>,
    pub(crate) purpose: Option<PurposeParam>,
    pub(crate) in_seconds: Option<InSecondsParam>,
    pub(crate) at_step_end: Option<AtStepEndParam>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct WaitForChangeParams {
    pub(crate) display_id: DisplayIdParam,
    pub(crate) window_id: WindowIdParam,
    pub(crate) root: Option<TreeRootParam>,
    pub(crate) max_depth: Option<MaxDepthParam>,
    /// Fire on any element appearing, changing or going away. Default: true unless appears or disappears is given.
    pub(crate) changed: Option<bool>,
    /// Fire when more elements match than that tree had, such as a new row. Give role, text or both.
    pub(crate) appears: Option<ElementMatchParam>,
    /// Fire when fewer elements match than that tree had, such as a spinner gone. Give role, text or both.
    pub(crate) disappears: Option<ElementMatchParam>,
    /// Seconds to wait, at most 120. Default 30; 0 checks once.
    #[schemars(range(min = 0.0, max = 120.0))]
    pub(crate) timeout_seconds: Option<f64>,
    pub(crate) turn: Option<TurnParam>,
    pub(crate) purpose: Option<PurposeParam>,
    pub(crate) in_seconds: Option<InSecondsParam>,
    pub(crate) at_step_end: Option<AtStepEndParam>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool::<GetWindowStateParams>(
            "get_window_state",
            "See one window",
            &[
                "Read one window's image and available controls. If the tree is unavailable, use computer with a display screenshot.",
                "Every element has a number in",
                "brackets that act_on_element takes, and its center in screenshot pixels. A number stays with its element;",
                "one whose element went away fails instead of hitting another, and one that may show another view since",
                "you read it fails with stale_element (see act_on_element). In a large window, read first with a small",
                "max_depth (a branch with unread children is marked \"more inside\"), then read that branch with root.",
                "On Android, window 1 is the screen and UI Automator provides the tree. On iOS, use computer with screenshots and coordinates.",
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
                "A newly detected menu is shown in a display screenshot. If right_click opens no menu, retry with real_input",
                "true in Auto or YOLO, then choose the visible item immediately with computer left_click and real_input true.",
                "press falls back to that click when the element has no press action; increment and decrement never do.",
                "Pressing a menubaritem lists that menu's items instead of opening it.",
                "set_value replaces a field's text. On a popupbutton or a web page's select it takes the exact full title of",
                "an item, case included, and never opens the menu: prefer it to opening a menu, which closes at the user's",
                "next key anywhere. read_text returns a text element's whole value and selection, which the tree cuts at",
                "80 characters: use it to copy. insert_text replaces the selection, or inserts at the caret: use it to paste.",
                "If an action is not confirmed, check the current value before retrying.",
                "If it fails with an internal error, call report_issue, even when another way then works.",
                "stale_element means nothing was done and the number may name another view's element: its role, label or",
                "window title changed, or your click, Return, Escape, Tab, up or down key, shortcut or drag, or the end of a",
                "takeover, came after your last read. Read the window again and use the new state's numbers.",
                "By default get the window image and changed rows, or the current tree if needed. Unchanged trees are omitted.",
                "For a full read use result state. For changes alone use changes (+ added, ~ changed, - gone).",
                "Use none to skip both. image overrides the picture choice. A real right_click includes the display",
                "image by default even with changes. root and max_depth scope the reply and its comparison, not the target.",
                "On Android: press, click and focus tap; double_click double-taps; right_click and show_menu long-press;",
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
