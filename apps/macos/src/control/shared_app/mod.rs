//! The agent's input for its window of the user's front app (#110). The
//! user works in one window of an app, such as a browser, while the agent
//! works in another of its windows. Posted keys would reach the user's
//! window, and a posted click would make the agent's window key and take
//! the user's typing. So nothing is posted there: text, Return, Escape,
//! Backspace, cmd+a and plain left clicks go through accessibility, to the
//! element the agent's last click picked, Tab and shift+Tab set focus on
//! the page's next or previous element, and everything else fails and
//! names the window that holds focus. The rules are in
//! `agent_screen_model::shared_app`.

use super::off;
use super::server::ControlError;
use crate::mac::shared_app::{self as beside, Hit, Selection};
use crate::mac::{ax, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::shared_app::{Focused, Front};
use gpui::AsyncApp;
use std::cell::RefCell;
use std::collections::HashMap;

mod actions_keys;
mod actions_pointer;
mod focus_guard;

pub(crate) use actions_keys::{key, type_text};
pub(crate) use actions_pointer::{click, click_unverified, set_press_check};

/// The agent's window, in an app that is the user's front app with
/// another window focused.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Beside {
    pub target: WindowTarget,
    /// The host app window that owns frontmost state and focus checks
    /// (equals `target` for ordinary windows; differs for out-of-process
    /// hosted panels such as `NSOpenPanel`, #696).
    pub host: WindowTarget,
    /// The window that has focus (either the user's window, or another window
    /// on the agent's display when `on_agent_display` is true).
    pub focused: u32,
    /// True when `focused` is another window on the same Agent Display while
    /// the app also has a user window off-display (`#162` / `#696`).
    pub on_agent_display: bool,
}

impl Beside {
    pub(crate) const fn users_window(target: WindowTarget, focused: u32) -> Self {
        Self {
            target,
            host: target,
            focused,
            on_agent_display: false,
        }
    }

    pub(crate) const fn agent_display(target: WindowTarget, focused: u32) -> Self {
        Self {
            target,
            host: target,
            focused,
            on_agent_display: true,
        }
    }

    pub(crate) const fn with_host(mut self, host: WindowTarget) -> Self {
        self.host = host;
        self
    }
}

/// The state of `host`'s app, and its focused window when it is the
/// front app. For an out-of-process hosted panel (`target.pid != host.pid`),
/// classifies frontmost state by `host` and keeps multi-character stream
/// protection whenever the host app also has a user window (#696).
pub(crate) async fn front_for_host(
    target: WindowTarget,
    host: WindowTarget,
    cx: &AsyncApp,
) -> (Front, Option<u32>) {
    let pid = host.pid;
    if crate::mac::input::front() != Some(pid) {
        return (Front::No, None);
    }
    let is_remote = target.pid != host.pid;
    let window = host.window_id;
    let focused = if beside::focus_forced_unknown() {
        None
    } else {
        off(cx, move || {
            ax::focused_window_id(pid).map(|focused| Focused {
                window: focused,
                on_target_display: (is_remote || focused != window)
                    && beside::on_display_of(window, focused),
                user_window: beside::user_window(pid),
            })
        })
        .await
    };
    let front = if is_remote {
        Front::of_remote(true, focused)
    } else {
        Front::of(true, focused, window)
    };
    (front, focused.map(|f| f.window))
}

/// The state of `target`'s app, and its focused window when it is the
/// front app.
pub(crate) async fn front(target: WindowTarget, cx: &AsyncApp) -> (Front, Option<u32>) {
    front_for_host(target, target, cx).await
}

/// Test hook (`debugFocusUnknown`): the front app's focused window reads
/// as unknown, as when the app doesn't answer in time.
pub(crate) fn force_focus_unknown(on: bool) {
    beside::force_focus_unknown(on);
}

/// The app's name and both windows' titles, for messages.
struct Names {
    app: String,
    user: String,
    agent: String,
}

fn names(b: Beside) -> Names {
    let user = windows::find(b.focused);
    let agent = windows::find(b.host.window_id).or_else(|| windows::find(b.target.window_id));
    let app = agent
        .as_ref()
        .or(user.as_ref())
        .map_or_else(|| "The app".into(), |w| w.app.clone());
    Names {
        app,
        user: title(user, b.focused),
        agent: title(agent, b.host.window_id),
    }
}

/// A window's title in quotes, or its number when it has none.
fn title(w: Option<windows::Window>, id: u32) -> String {
    w.map(|w| w.title)
        .filter(|t| !t.is_empty())
        .map_or_else(|| format!("window {id}"), |t| format!("\"{t}\""))
}

fn title_of(id: u32) -> String {
    title(windows::find(id), id)
}

/// An action refused only because the user's window of `target`'s app
/// has focus, before anything was sent: the caller queues it to run once
/// that app is no longer in front (`super::front_queue`). `why` says what
/// blocked it; the error carries the app for the queue.
fn blocked(target: WindowTarget, why: String) -> ControlError {
    let app = windows::find(target.window_id).map_or_else(|| "the app".into(), |w| w.app);
    ControlError {
        blocked: Some(Box::new((target.pid, app))),
        ..ControlError::front_blocked(why)
    }
}

const ROUTES: &str = "Beside the user's window, type puts text into the field your last click picked, through accessibility; Return confirms or presses what your last click picked, Escape cancels it, BackSpace and cmd+a edit the picked field, and Tab and shift+Tab move focus to the next or previous element of your page and pick it. Other keys have no route there that can't reach the user's window: use act_on_element, or wait until the user switches to another app. Agent Screen won't switch it for them.";

/// Keys that can't go in beside the user's window.
pub(crate) fn refusal(b: Beside, what: &str) -> ControlError {
    let n = names(b);
    if b.on_agent_display {
        return blocked(
            b.host,
            format!(
                "{app} is the user's front app and has another window on the user's screen while {focused} has focus on your display, so {what} was not posted as a key stream and nothing reached either window. Press a single key without repeat, use act_on_element, or wait until the user switches to another app. Agent Screen won't switch it for them.",
                app = n.app,
                focused = n.user,
            ),
        );
    }
    blocked(
        b.host,
        format!(
            "{app} is the user's front app with their window {user} focused, not your window {agent}. Keys posted to {app} reach {user}, so {what} was not sent, and nothing reached either window. {ROUTES}",
            app = n.app,
            user = n.user,
            agent = n.agent,
        ),
    )
}

/// Keys when accessibility didn't say which window has focus.
pub(crate) fn unknown_focus(target: WindowTarget, app: &str) -> ControlError {
    blocked(
        target,
        format!(
            "{app} is the foreground app, but Accessibility could not verify its focused window, so posted keys could reach the user's window. User idleness does not make this routing safe. The pending keys were refused. Use act_on_element set_value or a supported press action, or wait until the user switches to another app before retrying. Agent Screen will not switch it for them."
        ),
    )
}

/// What the agent's last click on each display picked.
struct Picked {
    window: WindowTarget,
    point: (f64, f64),
    /// The element, when the click went through accessibility; else it is
    /// found at `point` when needed.
    element: Option<ax::Element>,
    /// What the agent's last edit there left.
    selection: Option<Selection>,
}

thread_local! {
    static PICKED: RefCell<HashMap<DisplayId, Picked>> = RefCell::new(HashMap::new());
}

/// A click or an element picked at `point` in `window`: what keys beside the user's
/// window would go to later.
pub(crate) fn note_click(
    id: DisplayId,
    window: WindowTarget,
    point: (f64, f64),
    element: Option<ax::Element>,
) {
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window,
                point,
                element,
                selection: None,
            },
        )
    });
}

/// Posted keys may have moved focus away from what the last click picked,
/// as Tab does.
pub(crate) fn forget(id: DisplayId) {
    PICKED.with(|p| p.borrow_mut().remove(&id));
}

/// What the last click picked in a window, to take off the main thread.
struct Pick {
    /// The element, or None to find it at `point`.
    element: Option<ax::Sendable>,
    point: (f64, f64),
    selection: Option<Selection>,
}

/// What the last click picked in `target`'s window, and the agent's last
/// edit there.
fn picked(id: DisplayId, target: WindowTarget) -> Option<Pick> {
    PICKED.with(|p| {
        let p = p.borrow();
        let picked = p.get(&id).filter(|p| p.window == target)?;
        Some(Pick {
            element: picked.element.clone().map(ax::Sendable),
            point: picked.point,
            selection: picked.selection.clone(),
        })
    })
}

fn keep_selection(id: DisplayId, element: &ax::Sendable, selection: Selection) {
    PICKED.with(|p| {
        if let Some(picked) = p.borrow_mut().get_mut(&id) {
            picked.element = Some(element.get().clone());
            picked.selection = Some(selection);
        }
    });
}

fn nothing_picked(n: &Names) -> String {
    format!(
        "you haven't clicked anything in your window {} since your last keys, so nothing is picked for them",
        n.agent
    )
}

/// The picked element, found off the main thread.
async fn resolve(
    id: DisplayId,
    b: Beside,
    cx: &AsyncApp,
) -> Result<(ax::Sendable, Option<Selection>), String> {
    let Some(Pick {
        element,
        point,
        selection,
    }) = picked(id, b.target)
    else {
        return Err(nothing_picked(&names(b)));
    };
    let target = b.target;
    let element = off(cx, move || {
        element.or_else(|| match beside::hit(target, point) {
            Hit::Text(e) | Hit::Press(e) | Hit::Menu(e) => Some(ax::Sendable(e)),
            Hit::Nothing(..) | Hit::Unknown => None,
        })
    })
    .await;
    match element {
        Some(e) => Ok((e, selection)),
        None => Err(format!(
            "what your last click hit in your window {} is no field or control accessibility can reach",
            names(b).agent
        )),
    }
}

/// Why nothing is posted to a window of the user's front app whose
/// focused window accessibility couldn't name.
fn unverified(target: WindowTarget, what: &str) -> String {
    let app = windows::find(target.window_id).map_or_else(|| "The app".into(), |w| w.app);
    format!(
        "{app} is the user's front app, and Accessibility could not verify which of its windows has focus, so a posted {what} on your window could make it {app}'s key window and take the user's typing"
    )
}

/// Whether `pid` has a window on the user's screens, where they may be
/// working (`Front::shared`).
pub(crate) async fn user_window(pid: i32, cx: &AsyncApp) -> bool {
    off(cx, move || beside::user_window(pid)).await
}

/// Why the user may be working in another window of `target`'s app, for
/// a message, and the window its key commands act on.
struct Shared {
    lead: String,
    app: String,
    key_window: String,
}

/// The user's front app is `target`'s, with their window focused, or
/// with focus unknown while it has a window on the user's screens.
async fn shared(target: WindowTarget, cx: &AsyncApp) -> Option<Shared> {
    match front(target, cx).await {
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside::users_window(target, focused));
            Some(Shared {
                lead: format!(
                    "{} is the user's front app with their window {} focused",
                    n.app, n.user
                ),
                key_window: format!("the user's window {}", n.user),
                app: n.app,
            })
        }
        (Front::FocusUnknown, _) if user_window(target.pid, cx).await => {
            let app = windows::find(target.window_id).map_or_else(|| "The app".into(), |w| w.app);
            Some(Shared {
                lead: format!(
                    "{app} is the user's front app, it has a window on the user's screen, and Accessibility could not verify which of its windows has focus"
                ),
                key_window: "its key window, which may be the user's".into(),
                app,
            })
        }
        _ => None,
    }
}

/// What the agent hears about an element that left its app.
pub(crate) const MENU_ITEM_STALE: &str =
    "the menu item is no longer available; list the menu again";
/// What the agent hears when the app doesn't say where an element sits.
pub(crate) const MENU_UNANSWERED: &str =
    "the app did not answer Accessibility while reading its menu bar";

/// `act_on_element`'s press or click on an item of the app's own menu bar
/// while the user may be working in another of its windows (#110): the
/// command acts on the app's key window, the user's, so it is refused.
/// So is an element that can't be told from such an item.
/// An Electron app's item pressed with `real_input` goes through the Input
/// Queue before this.
pub(crate) async fn menu_bar_refusal(
    target: WindowTarget,
    action: &str,
    element: &ax::Sendable,
    cx: &AsyncApp,
) -> Option<ControlError> {
    if !matches!(action, "press" | "click") {
        return None;
    }
    let pid = target.pid;
    let e = ax::Sendable(element.get().clone());
    let place = off(cx, move || {
        let e = e.get();
        match ax::menu_place(e) {
            ax::MenuPlace::InBar(owner, _) if owner == pid => Some(Ok(beside::label(e))),
            ax::MenuPlace::InBar(..) | ax::MenuPlace::Elsewhere => None,
            ax::MenuPlace::Stale => Some(Err(MENU_ITEM_STALE)),
            ax::MenuPlace::Unanswered => Some(Err(MENU_UNANSWERED)),
        }
    })
    .await?;
    let Shared {
        lead,
        app,
        key_window,
    } = shared(target, cx).await?;
    let title = match place {
        Ok(title) => title,
        Err(why) => {
            return Some(ControlError::failed(format!(
                "{lead}, so {action} was not sent: Agent Screen could not rule out that the element is a command of {app}'s menu bar, which would act on {key_window} ({why}). Nothing ran."
            )));
        }
    };
    let electron = if crate::mac::app::is_electron(pid) {
        " For this Electron app, press it with real_input true: once the user allows it, Agent Screen brings your window forward and clicks the item."
    } else {
        ""
    };
    Some(ControlError::failed(format!(
        "{lead}, so {action} was not sent: \"{title}\" is an item of {app}'s menu bar, and a menu command acts on {app}'s key window, {key_window}, not on your window. Nothing ran.{electron} Otherwise use the controls in your window, or wait until the user switches to another app."
    )))
}

/// `act_on_element`'s `action` on `element` in `target`'s window, when the
/// user may be working in another window of its app (#110): `show_menu` is
/// refused, as the menu opens in the user's front app and takes their
/// keyboard, and so is a press or click on a control that opens a menu, or
/// text for a web field that takes it only with focus.
/// None where the action may go ahead.
pub(crate) async fn element_refusal(
    target: WindowTarget,
    action: &str,
    element: &ax::Sendable,
    cx: &AsyncApp,
) -> Option<ControlError> {
    let writes = matches!(action, "set_value" | "insert_text");
    if !writes && !matches!(action, "press" | "click" | "show_menu") {
        return None;
    }
    let Shared { lead, app, .. } = shared(target, cx).await?;
    if writes {
        let e = ax::Sendable(element.get().clone());
        return off(cx, move || ax::needs_webkit_focus(e.get()))
            .await
            .then(|| {
                ControlError::failed(format!(
                    "{lead}, so {action} was not sent: this field takes text only once it has focus, and focusing it could take the user's keyboard. Nothing was written. Wait until the user switches to another app."
                ))
            });
    }
    if action == "show_menu" {
        return Some(ControlError::failed(format!(
            "{lead}, so show_menu was not sent: the menu it opens shows in {app}, the user's front app, and an open menu takes the user's keyboard. Nothing was opened. Use press or set_value on the element, or wait until the user switches to another app."
        )));
    }
    let e = ax::Sendable(element.get().clone());
    let refusal = off(cx, move || {
        let e = e.get();
        beside::opens_menu(e).then(|| beside::menu_refusal(e))
    })
    .await?;
    Some(ControlError::failed(format!(
        "{lead}, so {action} was not sent: {refusal}."
    )))
}

/// A posted press, drag or click on `at` that would reach a window of the
/// user's front app other than its focused one, or one whose focused
/// window is unknown, takes the user's focus (#110): refused.
pub(crate) async fn posted_press_allowed(
    at: (f64, f64),
    what: &str,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    let Some((target, _)) = off(cx, move || crate::mac::input::window_at(at)).await else {
        return Ok(());
    };
    match front(target, cx).await {
        (Front::No | Front::TargetFocused | Front::AgentDisplayFocused, _) => Ok(()),
        // All the app's windows on Agent Displays: none of the user's can
        // have focus, as in a Java app that never says which one does.
        (Front::FocusUnknown, _) if !user_window(target.pid, cx).await => Ok(()),
        // Refused before anything was sent: act_on_element's clicks wait
        // in the Input Queue (`super::front_queue`); a drag or button
        // press doesn't, and answers `failed`.
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside::users_window(target, focused));
            Err(blocked(
                target,
                format!(
                    "{app} is the user's front app with their window {user} focused, and a posted {what} on your window {agent} would make it {app}'s key window and take the user's typing, so nothing was sent. Use act_on_element, or wait until the user switches to another app.",
                    app = n.app,
                    user = n.user,
                    agent = n.agent,
                ),
            ))
        }
        _ => Err(blocked(
            target,
            format!(
                "{}. Nothing was sent. Retry after a moment, when the app answers, or use act_on_element.",
                unverified(target, what)
            ),
        )),
    }
}

/// A click bound to an element's window sent nothing: as it was about to
/// go out, after the wait for another display's input, the user's window
/// of `target`'s app had focus (`mac::shared_app::posts_to`). The caller
/// queues it.
pub(crate) fn took_focus(target: WindowTarget) -> ControlError {
    let app = windows::find(target.window_id).map_or_else(|| "the app".into(), |w| w.app);
    blocked(
        target,
        format!(
            "the user's window of {app} took focus as the click on your window was about to go out, and a posted click would have taken that focus from them, so nothing was sent"
        ),
    )
}

/// A click of `count` presses that went out in part: a press after the
/// first was held back, as the user's window of the app took focus, the
/// element's window left the point or the pop-up there moved. Final, so it is never sent again and
/// never pressed more times than asked.
pub(crate) fn partial_click(count: i64) -> ControlError {
    ControlError::failed(format!(
        "only part of the {count}-press click went in: after the first press, the user's window of the app took focus, or the window at the point moved, changed size or left it, so the rest was held back. It will not be sent again. Take a screenshot to see what the first press did before you act again"
    ))
    .with_sent(true)
}

/// `act_on_element`'s press on an element that lists no `AXPress`, in a window
/// of the user's front app whose other window may have focus (#219). An
/// accessibility press there would do nothing, as in Dia, and a posted
/// click could take the user's focus. Nothing was sent: the caller queues
/// it as a click at the element's center.
pub(crate) async fn unlisted_press(target: WindowTarget, cx: &AsyncApp) -> ControlError {
    let none = "the element lists no accessibility press, as a page element in Dia doesn't, so an accessibility press would do nothing";
    match front(target, cx).await {
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside::users_window(target, focused));
            blocked(
                target,
                format!(
                    "{app} is the user's front app with their window {user} focused, and {none}, and a posted click on your window {agent} would make it {app}'s key window and take the user's typing, so nothing was sent",
                    app = n.app,
                    user = n.user,
                    agent = n.agent,
                ),
            )
        }
        _ => blocked(
            target,
            format!(
                "{}, and {none}, so nothing was sent",
                unverified(target, "click")
            ),
        ),
    }
}
