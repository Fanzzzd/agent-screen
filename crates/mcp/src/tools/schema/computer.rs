//! The computer tool: input to a whole display.

use super::super::args::opt_whole_i64;
use super::apps::DispositionParam;
use super::parameters::{
    AtStepEndParam, Coordinate, DisplayIdParam, ExpectSecondsParam, InSecondsParam, PurposeParam,
    Region, TurnParam,
};
use super::{PLAIN, tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::AsRefStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ComputerActionParam {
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

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScrollDirectionParam {
    Up,
    Down,
    Left,
    Right,
}

/// An action of `then`; its fields mean what they mean for the first one.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextAction {
    pub(crate) action: ComputerActionParam,
    pub(crate) coordinate: Option<Coordinate>,
    pub(crate) start_coordinate: Option<Coordinate>,
    pub(crate) text: Option<String>,
    pub(crate) scroll_direction: Option<ScrollDirectionParam>,
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) scroll_amount: Option<i64>,
    pub(crate) duration: Option<f64>,
}

impl NextAction {
    pub(crate) fn on(self, display_id: DisplayIdParam) -> ComputerParams {
        ComputerParams {
            display_id,
            action: self.action,
            coordinate: self.coordinate,
            start_coordinate: self.start_coordinate,
            region: None,
            text: self.text,
            scroll_direction: self.scroll_direction,
            scroll_amount: self.scroll_amount,
            then: None,
            duration: self.duration,
            screenshot: None,
            finish: None,
            real_input: None,
            via_input_method: None,
            input_source: None,
            expect_seconds: None,
            turn: None,
            purpose: None,
            in_seconds: None,
            at_step_end: None,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ComputerParams {
    pub(crate) display_id: DisplayIdParam,
    pub(crate) action: ComputerActionParam,
    pub(crate) coordinate: Option<Coordinate>,
    pub(crate) start_coordinate: Option<Coordinate>,
    pub(crate) region: Option<Region>,
    /// type: the text. key: an xdotool chord such as "Return", "cmd+l" or "cmd+shift+t"; hold_key: the key to hold. Clicks, unheld mouse_move, drags and scroll: held modifiers such as "shift" or "cmd+shift".
    pub(crate) text: Option<String>,
    /// up, down, left or right. Default down.
    pub(crate) scroll_direction: Option<ScrollDirectionParam>,
    /// Scroll wheel clicks, each about 10 points in a Mac app and 40 in a web page. Default 3.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) scroll_amount: Option<i64>,
    /// More actions to run after this one, in order, in the same call: use it whenever you already know the next steps, such as filling in a form. Leave waits out: the display settles between actions, and before the screenshot at the end. It stops at the first that fails. Any action but screenshot, zoom and cursor_position.
    #[schemars(length(max = 20))]
    pub(crate) then: Option<Vec<NextAction>>,
    /// Seconds: for wait, at most 30; for hold_key, at most 10.
    pub(crate) duration: Option<f64>,
    /// false returns only the action's text, without the screenshot, for steps you don't need to see, such as a run of key presses. Default true.
    pub(crate) screenshot: Option<bool>,
    /// On your own Mac display, not a phone or the user's screen, with the action you expect to be the task's last there: close its windows once the user dismisses the display, or keep them for the user. It replaces set_disposition and end_display, so answer as soon as the screenshot shows the result: the display ends by itself after a minute. If it doesn't show it, go on: your next call on the display keeps it open, until you pass finish again or call end_display.
    pub(crate) finish: Option<DispositionParam>,
    /// Use the real pointer after background input failed. Applies to left_click, double_click, triple_click, left_click_drag and left_mouse_down. On an Agent Display, right_click requires a grant opened by Auto or YOLO.
    pub(crate) real_input: Option<bool>,
    /// For type and key: send the keys through the user's input method (pinyin, Japanese, Korean) so they compose; text is then the keys to press, such as "nihao " for 你好. Compose and commit in one call, at most 250 keys. It briefly brings the app to the front and uses the user's keyboard: only to test input-method behavior.
    pub(crate) via_input_method: Option<bool>,
    /// With via_input_method: the input source for the call, such as com.apple.inputmethod.SCIM.ITABC. Default: the current one.
    pub(crate) input_source: Option<String>,
    pub(crate) expect_seconds: Option<ExpectSecondsParam>,
    pub(crate) turn: Option<TurnParam>,
    pub(crate) purpose: Option<PurposeParam>,
    pub(crate) in_seconds: Option<InSecondsParam>,
    pub(crate) at_step_end: Option<AtStepEndParam>,
}

pub(super) fn tools() -> Vec<Value> {
    let idle = agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000;
    let max = agent_screen_model::popup_hold::POPUP_HOLD_MAX_MS / 1000;
    vec![tool::<ComputerParams>(
        "computer",
        "Operate the display",
        &[
            "See and operate your Agent Display. Coordinates are screenshot pixels from the display's top-left corner.",
            "Each action returns a fresh screenshot, unless screenshot is false; cursor_position returns text only,",
            "and zoom returns a region at up to twice the detail, to read small text (aim with the full screenshot).",
            "When you know the next steps already, send them together in then: one call, one screenshot at the end.",
            "On the last step you expect, pass finish too: it saves you the calls that tidy up.",
            "For a result that takes time, such as a page load, a report or a sent message, call wait_for_change instead of wait:",
            "it returns as soon as the window's tree changes, with what changed. On a phone, or where wait_for_change is refused, use wait.",
            "type sends about 200 characters a second: for long text in a field, use act_on_element insert_text.",
            "Keys go to the window you last clicked; after a shortcut opens a window, click in it before typing.",
            "Apps here stay in the background. In a native Mac app shortcuts such as cmd+z and cmd+b work; in a web page or an Electron app",
            "those that act on the selection do nothing. App commands such as cmd+n, and cmd+a, work in both.",
            "cmd+c and cmd+x are refused, as the clipboard is the user's: use act_on_element read_text, insert_text or set_value.",
            "The strip at the top takes no clicks: reach an app's menus through the menu bar list at the end of get_window_state.",
            "When the app is also the user's front app, with another of its windows focused, a single left click and type",
            "go in through accessibility. Other input waits up to 30 s for that window to lose focus, then returns",
            "input_pending with a request_id. It runs only while a call waits, so after any input_pending call input_queue",
            "wait with that request_id before any other action on this display, and repeat it while the state is queued, approved, waiting_for_app or running.",
            "If wait answers ready true, repeat the same action: that runs it.",
            "It runs once the user leaves, or at once if they press Let the agent continue. Another action of yours on the display",
            "replaces it, and end_display drops it.",
            "The text says how input went in.",
            "On a phone: left_click taps, double_click double-taps, right_click long-presses, left_click_drag swipes, scroll",
            "swipes the content, and key takes one phone key: home, back, recents, power, lock, volume_up, volume_down, mute, enter or backspace.",
            "On an Agent Display, mouse_move triggers web hover through a DevTools pipe. Native title tooltips follow the system pointer, and moving outside the page to a toolbar or another window leaves hover on the previous page.",
            "In a native app that started after Agent Screen, it brings up what shows under the pointer. Tooltips never open. Pages without a pipe may not react.",
            "For a drag left_click_drag can't express, use left_mouse_down, mouse_move steps, then left_mouse_up;",
            "without a coordinate they act at the pointer.",
            "A drag that needs the user's pointer, such as one from one app to another, returns input_pending: nothing was sent; see input_queue.",
            "Click with the normal background route first. If the screenshot shows a click had no effect, retry the same left,",
            "double or triple click with real_input true, which asks the user to allow their real pointer. Never on the first try.",
            "If a background right_click opens no context menu, retry right_click with real_input true in Auto or YOLO.",
            "Check the screenshot and immediately left_click the visible menu item with real_input true on the same display.",
            "Ask and manual Allow cannot keep the context menu open. Try act_on_element show_menu if the element is listed.",
            "Some apps show their own pop-ups, as a profile card or a more menu, only while in front: the text then says a pop-up",
            "closed at once. Open it with real_input true. In Auto and YOLO the app stays in front for your next action.",
            &format!(
                "Typing restarts the {idle} s timer. Each hold lasts at most {max} s from the click that opened the pop-up."
            ),
            "Choose with a normal click. A click aimed at a pop-up that closed",
            "since your last screenshot is refused and sends nothing.",
        ],
        PLAIN,
    )]
}
