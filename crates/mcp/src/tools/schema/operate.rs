//! The operate tool: open an app, act in it and see the result, in one call.

use super::super::args::opt_whole_i64;
use super::computer::ScrollDirectionParam;
use super::parameters::Coordinate;
use super::{OPEN_WORLD, always_load, tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::AsRefStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum Do {
    Click,
    DoubleClick,
    RightClick,
    Hover,
    Set,
    Type,
    Key,
    Scroll,
    Drag,
    Wait,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Place {
    #[default]
    On,
    Before,
    After,
}

/// One step, on an element by its number or name, or at a point.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Step {
    pub(crate) r#do: Do,
    /// The element's bracketed number in the latest view.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) element: Option<i64>,
    /// Instead of element: its whole name, exactly as the view would show it. For what an earlier step of this call brings up or moves, so you need no view in between. A control goes before a heading, group or text of the same name. The step fails with nothing done when several have it, or when the window is too large to read whole. Not for wait, nor for key, which goes to the field that has focus.
    pub(crate) name: Option<String>,
    /// Instead of element, for what has no number.
    pub(crate) at: Option<Coordinate>,
    /// drag: the element to drop on.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) to_element: Option<i64>,
    /// drag: the name of what to drop on, instead of to_element. In a drag, a name inside a table or list row means that row.
    pub(crate) to_name: Option<String>,
    /// drag: where at to_element. before or after a row reorders a list; default on.
    pub(crate) place: Option<Place>,
    /// drag: the point to drop at, for what has no number.
    pub(crate) to: Option<Coordinate>,
    /// set: the field's new text, a pop-up's item, or a checkbox's true or false. type: the text. key: a chord such as "Return" or "cmd+z".
    pub(crate) text: Option<String>,
    /// scroll: default down.
    pub(crate) direction: Option<ScrollDirectionParam>,
    /// scroll: wheel clicks, default 3.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) amount: Option<i64>,
    /// wait: how long, at most 30. Rarely needed: the app settles after each step.
    pub(crate) seconds: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperateParams {
    /// The app to work in, by name. Give it on the first call and to switch apps, where it goes on in the window you already have; leave it out to go on in the window you saw last.
    pub(crate) app: Option<String>,
    /// A file path or URL to open in app.
    pub(crate) open: Option<String>,
    /// When the task is about a window the user already has open: their words that say so, quoted exactly. Takes that window, and gives it back when you are done. Without it, app opens a window of its own unless you have one.
    pub(crate) user_instruction: Option<String>,
    /// Go on in this window of yours instead, by its number, on any of your displays.
    #[serde(default, deserialize_with = "opt_whole_i64")]
    pub(crate) window: Option<i64>,
    /// What to do, in order. Send every step you already know, such as all fields of a form and then its button. It stops at a step that fails or once another window comes up, and says which steps ran. With no steps it only looks.
    #[schemars(length(max = 30))]
    pub(crate) steps: Option<Vec<Step>>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![always_load(tool::<OperateParams>(
        "operate",
        "Operate an app in the background",
        &[
            "Work in a Mac app or a web page without touching the user's pointer, keyboard or focus. One call opens the app,",
            "runs your steps and returns the window in front: its elements with their numbers, and a picture.",
            "Use it for any task that needs a screen, in place of open -a, AppleScript or screencapture.",
            "Prefer element to at. After each element the view writes \"at (x,y)\", its center in display pixels, and its size; at takes the same pixels.",
            "hover brings up what most native apps show only under the pointer. When you know the name of the button you want there, send the hover and a click with that name in one call; the click does nothing when no element has the name. No tooltip opens: the view shows its text as help where a control has no name.",
            "Numbers are good for the latest view only; after a step that brings up or moves things, use name. The view shows whether a step worked, so don't look again.",
            "There is nothing to close or hand back: answer as soon as the view shows the result.",
            "cmd+c and cmd+x are refused, as the clipboard is the user's.",
            "Call it first, with no other tool loaded: it is enough for most tasks. For logins, phones, recordings, real input or several displays, use the other agent-screen tools.",
        ],
        OPEN_WORLD,
    ))]
}
